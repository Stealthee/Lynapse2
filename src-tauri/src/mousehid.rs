// Razer Viper V3 Pro over /dev/hidraw: a userspace stand-in for the razermouse kernel driver, used only when
// that driver isn't bound (see bshid.rs, which owns the device registry and the virtual sysfs-style paths).
//
// Razer's mouse protocol is a 90-byte feature report (no report id) on USB interface 0: SET_REPORT the request, wait,
// GET_REPORT the answer. hidraw's HIDIOCSFEATURE / HIDIOCGFEATURE do exactly those two control transfers.
//   [0]=status, [1]=transaction id (0x1f), [2..4]=remaining packets, [4]=0, [5]=data size, [6]=class, [7]=command
//   (bit 7 = read), [8..88]=arguments, [88]=XOR of bytes 2..87, [89]=0
// Attribute names and formats match the driver's sysfs files (dpi, dpi_stages are binary, big-endian).

use crate::bshid::{Backend, VROOT};
use parking_lot::Mutex;
use std::{
    fs, io,
    os::fd::AsRawFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

pub const PID_WIRED: &str = "00c0";
pub const PID_DONGLE: &str = "00c1";
const LEN: usize = 90;
const TID: u8 = 0x1f;
const MAX_STAGES: usize = 5;

type Report = [u8; LEN];

fn report(class: u8, cmd: u8, size: u8, args: &[u8]) -> Report {
    let mut r = [0u8; LEN];
    r[1] = TID;
    r[5] = size;
    r[6] = class;
    r[7] = cmd;
    r[8..8 + args.len()].copy_from_slice(args);
    r[88] = r[2..88].iter().fold(0, |a, b| a ^ b);
    r
}

/// HIDIOCSFEATURE (nr 6) / HIDIOCGFEATURE (nr 7): _IOC(READ|WRITE, 'H', nr, len)
fn feature_req(nr: u32) -> u32 {
    (3 << 30) | ((LEN as u32 + 1) << 16) | ((b'H' as u32) << 8) | nr
}

fn inval() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}

// dongle (extended polling command), and the cable's plain one
const RATES_EXT: [(u16, u8); 7] = [(8000, 0x01), (4000, 0x02), (2000, 0x04), (1000, 0x08), (500, 0x10), (250, 0x20), (125, 0x40)];
const RATES: [(u16, u8); 3] = [(1000, 0x01), (500, 0x02), (125, 0x08)];

fn dpi_report(raw: &[u8]) -> io::Result<Report> {
    let (x, y) = match raw {
        [a, b] => (u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*a, *b])),
        [a, b, c, d] => (u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d])),
        _ => return Err(inval()),
    };
    let ([xh, xl], [yh, yl]) = (x.clamp(100, 45000).to_be_bytes(), y.clamp(100, 45000).to_be_bytes());
    Ok(report(0x04, 0x05, 0x07, &[1, xh, xl, yh, yl, 0, 0]))
}

/// raw = [active stage (from 1), then x, y (big-endian u16) per stage]
fn stages_report(raw: &[u8]) -> io::Result<Report> {
    let Some((&active, rest)) = raw.split_first() else { return Err(inval()) };
    let n = rest.len() / 4;
    if rest.len() % 4 != 0 || !(1..=MAX_STAGES).contains(&n) || active < 1 || active as usize > n {
        return Err(inval());
    }
    let mut a = vec![1, active, n as u8];
    for (i, s) in rest.chunks_exact(4).enumerate() {
        a.push(i as u8);
        a.extend_from_slice(s);
        a.extend_from_slice(&[0, 0]);
    }
    Ok(report(0x04, 0x06, 0x26, &a))
}

/// Answer to the stages query -> the driver's dpi_stages bytes.
fn parse_stages(r: &Report) -> Vec<u8> {
    let args = &r[8..8 + (r[5] as usize).min(80)];
    if args.len() < 3 {
        return vec![];
    }
    let mut out = vec![args[1]];
    for i in 0..args[2] as usize {
        let Some(s) = args.get(4 + i * 7..8 + i * 7) else { break };
        out.extend_from_slice(s);
    }
    out
}

pub struct Mouse {
    node: String,
    pid: String,
    file: Mutex<fs::File>,
    alive: AtomicBool,
}

pub fn open(node: &str, pid: &str) -> io::Result<Arc<dyn Backend>> {
    let f = fs::OpenOptions::new().read(true).write(true).open(format!("/dev/{node}"))?;
    Ok(Arc::new(Mouse { node: node.into(), pid: pid.into(), file: Mutex::new(f), alive: AtomicBool::new(true) }))
}

impl Mouse {
    fn dongle(&self) -> bool {
        self.pid == PID_DONGLE
    }

    fn ioctl(&self, f: &fs::File, nr: u32, buf: &mut [u8; LEN + 1]) -> io::Result<()> {
        // SAFETY: the request encodes LEN + 1 bytes, the size of buf, which outlives the call
        let n = unsafe { libc::ioctl(f.as_raw_fd(), feature_req(nr) as _, buf.as_mut_ptr()) };
        if n >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ENODEV) {
            self.alive.store(false, Ordering::SeqCst); // unplugged
        }
        Err(e)
    }

    /// razer_get_report: one request, one answer
    fn exchange(&self, req: &Report) -> io::Result<Report> {
        let f = self.file.lock();
        let mut b = [0u8; LEN + 1]; // [0] = report id 0
        b[1..].copy_from_slice(req);
        self.ioctl(&f, 6, &mut b)?;
        thread::sleep(Duration::from_micros(if self.dongle() { 59_900 } else { 31_000 }));
        let mut b = [0u8; LEN + 1];
        self.ioctl(&f, 7, &mut b)?;
        Ok(b[1..].try_into().unwrap())
    }

    /// razer_send_payload: up to 5 tries. A mouse that is asleep or on another PC answers "timeout" (status 4).
    fn send(&self, req: Report) -> io::Result<Report> {
        let mut err = io::Error::from(io::ErrorKind::TimedOut);
        for _ in 0..5 {
            match self.exchange(&req) {
                Ok(r) if r[2..4] != req[2..4] || r[6..8] != req[6..8] => err = io::Error::other("answer to another request"),
                Ok(r) => match r[0] {
                    1 | 2 => return Ok(r), // busy (but done) / successful
                    5 => return Err(io::ErrorKind::Unsupported.into()),
                    4 => err = io::ErrorKind::TimedOut.into(),
                    s => err = io::Error::other(format!("mouse answered status {s}")),
                },
                Err(e) => err = e,
            }
            if !self.is_alive() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(err)
    }

    fn get(&self, class: u8, cmd: u8, size: u8) -> io::Result<Report> {
        self.send(report(class, cmd, size, &[]))
    }
}

const LED: &str = "hyperpolling_wireless_dongle_indicator_led_mode";

impl Backend for Mouse {
    fn node(&self) -> &str {
        &self.node
    }
    fn pid(&self) -> &str {
        &self.pid
    }
    fn path(&self) -> String {
        format!("{VROOT}/{}", self.node)
    }
    fn name(&self) -> &'static str {
        "Razer Viper V3 Pro"
    }
    fn kind(&self) -> &'static str {
        "mouse"
    }
    fn conn(&self) -> &'static str {
        if self.dongle() { "wireless" } else { "wired" }
    }
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
    fn attrs(&self) -> Vec<&'static str> {
        let mut a = vec![
            "charge_level", "charge_low_threshold", "charge_status", "device_idle_time", "device_serial", "device_type",
            "dpi", "dpi_stages", "firmware_version", "poll_rate", "version",
        ];
        if self.dongle() {
            a.push(LED);
        }
        a.sort();
        a
    }

    fn read_attr(&self, attr: &str) -> io::Result<Vec<u8>> {
        let s = match attr {
            "version" => "hidraw".to_string(),
            "device_type" => format!("{} ({})", self.name(), if self.dongle() { "Wireless" } else { "Wired" }),
            "firmware_version" => {
                let r = self.get(0x00, 0x81, 0x02)?;
                format!("v{}.{}", r[8], r[9])
            }
            "device_serial" => {
                let r = self.get(0x00, 0x82, 0x16)?;
                r[8..30].iter().take_while(|b| **b != 0).map(|b| *b as char).collect()
            }
            "charge_level" => self.get(0x07, 0x80, 0x02)?[9].to_string(),
            "charge_status" => self.get(0x07, 0x84, 0x02)?[9].to_string(),
            "charge_low_threshold" => self.get(0x07, 0x81, 0x01)?[8].to_string(),
            "device_idle_time" => {
                let r = self.get(0x07, 0x83, 0x02)?;
                u16::from_be_bytes([r[8], r[9]]).to_string()
            }
            "poll_rate" => {
                let (table, v) = if self.dongle() { (&RATES_EXT[..], self.get(0x00, 0xc0, 0x01)?[9]) } else { (&RATES[..], self.get(0x00, 0x85, 0x01)?[8]) };
                table.iter().find(|x| x.1 == v).map_or(0, |x| x.0).to_string()
            }
            "dpi" => {
                let r = self.get(0x04, 0x85, 0x07)?;
                format!("{}:{}", u16::from_be_bytes([r[9], r[10]]), u16::from_be_bytes([r[11], r[12]]))
            }
            "dpi_stages" => return Ok(parse_stages(&self.send(report(0x04, 0x86, 0x26, &[1]))?)),
            LED if self.dongle() => return Err(io::ErrorKind::PermissionDenied.into()), // write-only
            _ => return Err(io::ErrorKind::NotFound.into()),
        };
        Ok(format!("{s}\n").into_bytes())
    }

    fn write_attr(&self, attr: &str, raw: &[u8]) -> io::Result<()> {
        let int = || std::str::from_utf8(raw).ok().and_then(|s| s.trim().parse::<u16>().ok()).ok_or_else(inval);
        match attr {
            "dpi" => self.send(dpi_report(raw)?)?,
            "dpi_stages" => self.send(stages_report(raw)?)?,
            "poll_rate" => {
                let v = int()?;
                let find = |t: &[(u16, u8)]| t.iter().find(|x| x.0 == v).map(|x| x.1).ok_or_else(inval);
                if self.dongle() {
                    let b = find(&RATES_EXT)?;
                    // Synapse sends it twice, like the driver
                    self.send(report(0x00, 0x40, 0x02, &[0, b]))?;
                    self.send(report(0x00, 0x40, 0x02, &[1, b]))?
                } else {
                    self.send(report(0x00, 0x05, 0x01, &[find(&RATES)?]))?
                }
            }
            "device_idle_time" => self.send(report(0x07, 0x03, 0x02, &int()?.clamp(60, 900).to_be_bytes()))?,
            "charge_low_threshold" => self.send(report(0x07, 0x01, 0x01, &[int()?.clamp(0x0c, 0x3f) as u8]))?,
            LED if self.dongle() => {
                let m = int()?;
                self.send(report(0x07, 0x10, 0x01, &[if (1..=3).contains(&m) { m as u8 } else { 1 }]))?
            }
            a if self.attrs().contains(&a) => return Err(io::ErrorKind::PermissionDenied.into()), // read-only
            _ => return Err(io::ErrorKind::NotFound.into()),
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_layout() {
        let r = report(0x07, 0x80, 0x02, &[]);
        assert_eq!(&r[..9], &[0, 0x1f, 0, 0, 0, 2, 7, 0x80, 0]);
        assert_eq!(r[88], 2 ^ 7 ^ 0x80); // the transaction id is not part of the checksum
        assert_eq!(feature_req(6), 0xC05B4806);
        assert_eq!(feature_req(7), 0xC05B4807);
    }

    #[test]
    fn dpi() {
        assert_eq!(&dpi_report(&[0x03, 0x20]).unwrap()[5..15], &[7, 4, 5, 1, 3, 0x20, 3, 0x20, 0, 0]);
        assert_eq!(&dpi_report(&[0, 1, 0xff, 0xff]).unwrap()[9..13], &[0, 100, 0xaf, 0xc8]); // clamped
        assert!(dpi_report(&[1]).is_err());
    }

    #[test]
    fn stages_round_trip() {
        let raw = [2, 0x03, 0x20, 0x03, 0x20, 0x06, 0x40, 0x06, 0x40];
        let r = stages_report(&raw).unwrap();
        assert_eq!(&r[8..25], &[1, 2, 2, 0, 3, 0x20, 3, 0x20, 0, 0, 1, 6, 0x40, 6, 0x40, 0, 0]);
        assert_eq!(parse_stages(&r), raw);
        assert!(stages_report(&[3, 3, 0x20, 3, 0x20]).is_err()); // active stage past the end
        assert!(stages_report(&[0, 3, 0x20, 3, 0x20]).is_err());
        assert!(stages_report(&[1, 3, 0x20]).is_err());
    }
}
