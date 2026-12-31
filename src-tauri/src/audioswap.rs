// Audio Swap (BlackShark V3 and V3 Pro): when the headset is switched off, PC sound goes to the speakers the user picked (any number at
// once, with an optional boost + limiter) and the microphone to another one; when it is switched on, everything goes back.
//
// Headset state: the dongle keeps its sound card while the headset is off, so ask it over hidraw. A read-only GET
// (sidetone, class 0x19) answers the value when the headset is on and 0xff when it is off. With the razerkraken driver
// bound, the driver takes every other reply, hence the retries. Asked every few seconds at most: polling the headset
// faster can upset its radio link.
//
// Sound path: apps -> "lynapse_swap" sink (our own small PipeWire filter process, so nothing here ever restarts
// PipeWire) -> highpass, gain, limiter -> linked with pw-link to every chosen speaker. Streams are moved live with pactl.
use crate::enhance;
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Command,
    sync::LazyLock,
    thread::sleep,
    time::{Duration, Instant},
};

/// In the PipeWire device names of both the V3 and the V3 Pro.
const NEEDLE: &str = "BlackShark_V3";
/// HID_ID endings: 2.4 GHz dongles (V3 Pro, V3) and the same headsets on their USB cable.
const DONGLES: [&str; 2] = ["00001532:00000577", "00001532:0000057A"];
const CABLES: [&str; 2] = ["00001532:00000576", "00001532:00000579"];
const SWAP: &str = "lynapse_swap";
const SWAP_OUT: &str = "effect_output.lynapse-swap";
const UNIT: &str = "lynapse-audioswap.service";
/// Boost slider 0..100 = 0..20 dB of gain in front of the limiter.
const MAX_BOOST_DB: f64 = 20.0;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    /// "auto" (follow the headset) | "headset" | "speakers"
    pub mode: String,
    pub speakers: Vec<String>,
    /// source name; empty = leave the microphone alone
    pub mic: String,
    pub boost: f64,
    /// volume of the swap sink = what the volume keys change while swapped
    pub volume: u32,
    /// user's own names for speakers
    pub names: BTreeMap<String, String>,
    /// graphics cards switched to Pro Audio by "Show all monitors" -> their profile before (for the undo)
    pub cards: BTreeMap<String, String>,
}
impl Default for Config {
    fn default() -> Self {
        Config { enabled: false, mode: "auto".into(), speakers: vec![], mic: String::new(), boost: 0.0, volume: 50, names: BTreeMap::new(), cards: BTreeMap::new() }
    }
}

/// What to put back when the headset returns (kept on disk so a restart of Lynapse can't lose it).
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
struct Saved {
    away: bool,
    sink: String,
    source: String,
    /// app -> the device it was on ("" = it started while swapped)
    sinks: BTreeMap<String, String>,
    sources: BTreeMap<String, String>,
    /// where each app was last time, kept after the swap back: see plan_strays
    home_sinks: BTreeMap<String, String>,
    home_sources: BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Headset { On, Off, Unknown }

struct Engine { cfg: Config, headset: Headset, away: bool, error: String, kick: bool, /* re-open the monitors' sound outputs */ reopen: bool, /* last time a screen woke up */ woke: Option<Instant> }
static ENGINE: LazyLock<Mutex<Engine>> = LazyLock::new(|| {
    Mutex::new(Engine { cfg: read_json(&cfg_path()), headset: Headset::Unknown, away: read_json::<Saved>(&saved_path()).away, error: String::new(), kick: false, reopen: false, woke: None })
});
static KICK: Condvar = Condvar::new();

fn dir() -> PathBuf { dirs::config_dir().unwrap_or_default().join("razerctl") }
fn cfg_path() -> PathBuf { dir().join("audioswap.json") }
fn saved_path() -> PathBuf { dir().join("audioswap-state.json") }
fn read_json<T: Default + for<'a> Deserialize<'a>>(p: &PathBuf) -> T {
    fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}
fn write_json<T: Serialize>(p: &PathBuf, v: &T) {
    let _ = fs::create_dir_all(dir());
    let tmp = p.with_extension("tmp");
    if fs::write(&tmp, serde_json::to_vec_pretty(v).unwrap()).is_ok() { let _ = fs::rename(tmp, p); }
}

// ---------------------------------------------------------------- is the headset on?
fn headset_state() -> Headset {
    let mut nodes = vec![];
    for e in fs::read_dir("/sys/class/hidraw").into_iter().flatten().flatten() {
        let ue = fs::read_to_string(e.path().join("device/uevent")).unwrap_or_default().to_uppercase();
        if CABLES.iter().any(|c| ue.contains(c)) { return Headset::On }
        if DONGLES.iter().any(|c| ue.contains(c)) { nodes.push(e.file_name()) }
    }
    if nodes.is_empty() { return Headset::Off } // no dongle
    let mut q = [0u8; 64];
    (q[0], q[2], q[6], q[9], q[10]) = (0x02, 0x60, 4, 0x80, 0x19);
    q[62] = q[..62].iter().fold(0, |a, x| a ^ x);
    let mut off = false;
    'nodes: for n in nodes {
        // 0o4000 = O_NONBLOCK
        let Ok(mut f) = fs::OpenOptions::new().read(true).write(true).custom_flags(0o4000).open(PathBuf::from("/dev").join(n)) else { continue };
        for _ in 0..4 {
            if f.write_all(&q).is_err() { break }
            let t = Instant::now();
            let mut b = [0u8; 64];
            while t.elapsed() < Duration::from_millis(200) {
                match f.read(&mut b) {
                    Ok(64) if b[0] == 0x02 && b[10] == 0x19 && b[11] == 1 => {
                        if b[13] != 0xff { return Headset::On }
                        off = true;
                        continue 'nodes;
                    }
                    Ok(_) => {}
                    Err(_) => sleep(Duration::from_millis(10)),
                }
            }
        }
    }
    if off { Headset::Off } else { Headset::Unknown }
}

// ---------------------------------------------------------------- pactl / pw-link helpers
fn run(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}
fn list(what: &str) -> Vec<Value> {
    enhance::pactl_json(&["list", what]).as_array().cloned().unwrap_or_default()
}
fn s<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or("") }
fn volume_of(v: &Value) -> Option<u32> {
    v["volume"].as_object()?.values().next()?["value_percent"].as_str()?.trim_end_matches('%').parse().ok()
}

#[derive(Clone, Copy, PartialEq)]
enum Kind { Sink, Source }
impl Kind {
    fn name(self) -> &'static str { if self == Kind::Sink { "sink" } else { "source" } }
    fn devices(self) -> &'static str { if self == Kind::Sink { "sinks" } else { "sources" } }
    fn streams(self) -> &'static str { if self == Kind::Sink { "sink-inputs" } else { "source-outputs" } }
    fn mover(self) -> &'static str { if self == Kind::Sink { "move-sink-input" } else { "move-source-output" } }
}

/// Every device whose sound ends up in (or comes from) the headset.
fn is_headset(k: Kind, name: &str) -> bool {
    if name.ends_with(".monitor") { return false }
    let raw = name.contains(NEEDLE) && name.starts_with(if k == Kind::Sink { "alsa_output" } else { "alsa_input" });
    raw || match k {
        Kind::Sink => name == crate::THX_SINK || name == crate::THX_SINK_OLD || name == enhance::GAME_SINK || (name.starts_with("effect_input.") && name.contains("virtual-surround")),
        Kind::Source => name == enhance::MIC_SRC,
    }
}

#[derive(Clone)]
struct Stream { index: u64, key: String, dev: String, pinned: bool, wants_headset: bool }

fn stream_list(k: Kind, devs: &BTreeMap<u64, String>) -> Vec<Stream> {
    list(k.streams()).iter().filter_map(|v| {
        let p = &v["properties"];
        let (node, app) = (s(p, "node.name"), s(p, "application.name"));
        // a filter's own plumbing is never moved
        if node.starts_with("effect_") { return None }
        let key = if app.is_empty() { node } else { app };
        if key.is_empty() { return None }
        Some(Stream {
            index: v["index"].as_u64()?,
            key: key.to_string(),
            dev: devs.get(&v[k.name()].as_u64()?).cloned().unwrap_or_default(),
            pinned: !s(p, "target.object").is_empty(),
            wants_headset: is_headset(k, s(p, "target.object")),
        })
    }).collect()
}
fn devices(k: Kind) -> BTreeMap<u64, String> {
    list(k.devices()).iter().filter_map(|v| Some((v["index"].as_u64()?, s(v, "name").to_string()))).collect()
}

// ---------------------------------------------------------------- moving streams
/// Swapped: which streams to move to `to`. Fills `moved` with where each app was.
fn plan_away(k: Kind, streams: &[Stream], to: &str, moved: &mut BTreeMap<String, String>) -> Vec<(u64, String)> {
    let mut out = vec![];
    for st in streams {
        if is_headset(k, &st.dev) {
            moved.entry(st.key.clone()).or_insert_with(|| st.dev.clone());
            out.push((st.index, to.to_string()));
        } else if k == Kind::Sink && st.dev == to && !st.pinned {
            moved.entry(st.key.clone()).or_default();
        }
    }
    out
}
/// Headset back: which streams go where; handled apps leave `moved`. `fresh` = right after the switch, when changing
/// the default device may already have dragged a stream to the plain headset output.
fn plan_home(streams: &[Stream], have: &BTreeSet<String>, away: &str, default: &str, fresh: bool, moved: &mut BTreeMap<String, String>) -> Vec<(u64, String)> {
    let thx = [crate::THX_SINK, crate::THX_SINK_OLD].into_iter().find(|t| moved.values().any(|v| v == t));
    let (mut out, mut done) = (vec![], BTreeSet::new());
    for st in streams {
        let Some(was) = moved.get(&st.key) else { continue };
        // an app that started meanwhile joins the others (Spatial Audio if they use it)
        let to = if was.is_empty() { thx.unwrap_or(default).to_string() } else { was.clone() };
        if st.dev == to {
            done.insert(st.key.clone());
        } else if st.dev == away || (fresh && st.dev == default) {
            if have.contains(&to) {
                out.push((st.index, to));
                done.insert(st.key.clone());
            }
        } else if fresh {
            done.insert(st.key.clone()); // the user put it somewhere else
        }
    }
    moved.retain(|key, was| !done.contains(key) && !(fresh && was.is_empty()));
    out
}
/// Headset in use, but a stream sits on the swap speakers / swap mic: WirePlumber remembers the last device of each app
/// and puts an app's NEW streams there (e.g. the next video in a browser). Nothing belongs on the swap sink now.
/// The mic is a normal device others may use, so there only apps we once moved and that didn't ask for it themselves.
/// One that asked for the headset is ours to bring back: a single move can fail, and it would stay on the swap mic.
fn plan_strays(k: Kind, streams: &[Stream], have: &BTreeSet<String>, away: &str, default: &str, homes: &BTreeMap<String, String>) -> Vec<(u64, String)> {
    let thx = streams.iter().map(|x| x.dev.as_str()).find(|d| *d == crate::THX_SINK || *d == crate::THX_SINK_OLD);
    streams.iter().filter(|x| x.dev == away && (k == Kind::Sink || ((!x.pinned || x.wants_headset) && homes.contains_key(&x.key)))).filter_map(|x| {
        let to = homes.get(&x.key).map(String::as_str).filter(|h| have.contains(*h)).or(thx).unwrap_or(default);
        (to != away && !to.is_empty()).then(|| (x.index, to.to_string()))
    }).collect()
}
fn apply_moves(k: Kind, moves: Vec<(u64, String)>) {
    for (i, to) in moves { let _ = Command::new("pactl").args([k.mover(), &i.to_string(), &to]).output(); }
}
fn default_dev(k: Kind) -> String { run("pactl", &[&format!("get-default-{}", k.name())]).trim().to_string() }
fn set_default(k: Kind, to: &str) { let _ = Command::new("pactl").args([&format!("set-default-{}", k.name()), to]).output(); }

/// Should the default device change too? Only when it is the (now silent) headset; anything else is the user's choice.
/// `was` = what to restore later, empty if we didn't touch it.
fn plan_default(k: Kind, cur: &str, to: &str, first: bool, was: &mut String) -> bool {
    // still on our own sink, e.g. after a crash: keep what we knew
    if cur == to && k == Kind::Sink { return false }
    let change = cur != to && is_headset(k, cur);
    if first { was.clear() }
    if change && was.is_empty() { *was = cur.to_string() }
    change
}
fn away_dev(k: Kind, cfg: &Config) -> &str { if k == Kind::Sink { SWAP } else { &cfg.mic } }

/// Move everything to the speakers / other mic. `first` = the headset was just switched off.
fn to_away(cfg: &Config, sv: &mut Saved, first: bool) {
    for k in [Kind::Sink, Kind::Source] {
        let to = away_dev(k, cfg);
        let devs = devices(k);
        if to.is_empty() || !devs.values().any(|d| d == to) { continue }
        let moved = if k == Kind::Sink { &mut sv.sinks } else { &mut sv.sources };
        // streams first: changing the default drags some of them along, and then we no longer know where they were
        let moves = plan_away(k, &stream_list(k, &devs), to, moved);
        let homes: Vec<_> = moved.iter().filter(|(_, d)| !d.is_empty()).map(|(a, d)| (a.clone(), d.clone())).collect();
        (if k == Kind::Sink { &mut sv.home_sinks } else { &mut sv.home_sources }).extend(homes);
        let cur = default_dev(k);
        let default = plan_default(k, &cur, to, first, if k == Kind::Sink { &mut sv.sink } else { &mut sv.source });
        // saved before anything moves, so a crash halfway can still be undone
        sv.away = true;
        write_json(&saved_path(), sv);
        apply_moves(k, moves);
        if default { set_default(k, to) }
    }
    sv.away = true;
}
/// Put everything back. `fresh` = the headset was just switched on.
fn to_home(cfg: &Config, sv: &mut Saved, fresh: bool) {
    for k in [Kind::Sink, Kind::Source] {
        let away = away_dev(k, cfg);
        let devs = devices(k);
        let have: BTreeSet<String> = devs.values().cloned().collect();
        let raw = have.iter().find(|d| is_headset(k, d) && d.contains(NEEDLE) && !(k == Kind::Sink && d.contains("chat"))).cloned().unwrap_or_default();
        if fresh {
            let was = if k == Kind::Sink { &sv.sink } else { &sv.source };
            let to = if have.contains(was) { was.clone() } else { raw.clone() };
            // the swap mic may simply be the user's own default: only take it back if we set it
            let ours = k == Kind::Sink || !was.is_empty();
            if ours && !away.is_empty() && default_dev(k) == away && !to.is_empty() { set_default(k, &to) }
        }
        let moved = if k == Kind::Sink { &mut sv.sinks } else { &mut sv.sources };
        if away.is_empty() { moved.clear(); continue }
        let (streams, default) = (stream_list(k, &devices(k)), default_dev(k));
        let mut moves = plan_home(&streams, &have, away, &default, fresh, moved);
        let homes = if k == Kind::Sink { &sv.home_sinks } else { &sv.home_sources };
        for m in plan_strays(k, &streams, &have, away, &default, homes) {
            if !moves.iter().any(|x| x.0 == m.0) { moves.push(m) }
        }
        apply_moves(k, moves);
    }
    sv.away = false;
}

// ---------------------------------------------------------------- the swap sink (own PipeWire filter process)
fn gain_db(boost: f64) -> f64 { boost.clamp(0.0, 100.0) / 100.0 * MAX_BOOST_DB }

fn chain_conf(boost: f64, so: &str) -> String {
    let dynp = |gain: f64, thr: f64, ratio: f64| format!(
        "\"Input gain (dB)\" = {gain:.2} \"Expander threshold (dB)\" = -120 \"Expander ratio\" = 1 \"Expander floor (dB)\" = -200 \"Mute threshold (dB)\" = -200 \"Gate threshold (dB)\" = -200 \"Compressor threshold (dB)\" = {thr} \"Compressor ratio\" = {ratio} \"Knee (dB)\" = 0 \"Attack (ms)\" = 0 \"Release (ms)\" = 150 \"Peak detect\" = 1 \"Detector window (ms)\" = 20");
    // same graph for left and right: PipeWire runs it once per channel
    format!("# Generated by Lynapse (headset > Audio Swap); changes here are overwritten.
context.properties = {{ log.level = 1 }}
context.spa-libs = {{ audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }}
context.modules = [
  {{ name = libpipewire-module-rt flags = [ ifexists nofail ] }}
  {{ name = libpipewire-module-protocol-native }}
  {{ name = libpipewire-module-client-node }}
  {{ name = libpipewire-module-adapter }}
  {{ name = libpipewire-module-filter-chain
    args = {{
      node.description = \"Audio Swap speakers\"
      media.name = \"Audio Swap speakers\"
      filter.graph = {{
        nodes = [
          {{ type = builtin name = hp label = bq_highpass control = {{ \"Freq\" = 80 \"Q\" = 0.707 }} }}
          {{ type = ladspa name = lim plugin = \"{so}\" label = razer_dyn control = {{ {d} }} }}
        ]
        links = [ {{ output = \"hp:Out\" input = \"lim:Input\" }} ]
        inputs = [ \"hp:In\" ]
        outputs = [ \"lim:Output\" ]
      }}
      audio.rate = 48000
      audio.channels = 2
      audio.position = [ FL FR ]
      capture.props = {{ node.name = \"{SWAP}\" media.class = Audio/Sink }}
      playback.props = {{ node.name = \"{SWAP_OUT}\" node.autoconnect = false node.passive = true }}
    }}
  }}
]
", d = dynp(gain_db(boost), -1.0, 100.0))
}
fn chain_up() -> bool { run("pactl", &["list", "short", "sinks"]).lines().any(|l| l.split('\t').nth(1) == Some(SWAP)) }
fn set_volume(v: u32) { let _ = Command::new("pactl").args(["set-sink-volume", SWAP, &format!("{}%", v.min(100))]).output(); }
fn set_boost(boost: f64) { let _ = enhance::push_raw(&[SWAP, SWAP_OUT], &[("lim:Input gain (dB)", gain_db(boost))]); }

fn chain_start(cfg: &Config) -> Result<(), String> {
    let so = enhance::ensure_so()?;
    let conf = dir().join("audioswap.conf");
    fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    fs::write(&conf, chain_conf(cfg.boost, &so)).map_err(|e| e.to_string())?;
    chain_stop();
    let out = Command::new("systemd-run")
        .args(["--user", "--quiet", "--collect", &format!("--unit={UNIT}"), "--description=Lynapse Audio Swap speakers",
               "--property=BindsTo=pipewire.service", "--property=After=pipewire.service", "pipewire", "-c"])
        .arg(&conf).output().map_err(|e| format!("systemd-run: {e}"))?;
    if !out.status.success() { return Err(format!("could not start the speaker filter: {}", String::from_utf8_lossy(&out.stderr).trim())) }
    for _ in 0..40 {
        sleep(Duration::from_millis(100));
        if chain_up() { set_volume(cfg.volume); return Ok(()) }
    }
    Err(format!("the speaker filter did not load (journalctl --user -u {UNIT})"))
}
fn chain_stop() { let _ = Command::new("systemctl").args(["--user", "stop", UNIT]).output(); }

/// The two playback ports to feed on each sink (pro-audio devices call theirs AUX0/AUX1).
fn ports_for(sink: &str, inputs: &str) -> Option<[String; 2]> {
    let pre = format!("{sink}:playback_");
    let p: Vec<&str> = inputs.lines().map(str::trim).filter(|l| l.starts_with(&pre)).collect();
    let find = |n: &str| p.iter().find(|x| x[pre.len()..] == *n).map(|x| x.to_string());
    for (l, r) in [("FL", "FR"), ("AUX0", "AUX1"), ("MONO", "MONO")] {
        if let (Some(a), Some(b)) = (find(l), find(r)) { return Some([a, b]) }
    }
    match p.as_slice() { [] => None, [a] => Some([a.to_string(), a.to_string()]), [a, b, ..] => Some([a.to_string(), b.to_string()]) }
}
/// Links that exist now out of the swap filter, from `pw-link -l`.
fn parse_links(l: &str) -> BTreeSet<(String, String)> {
    let (mut out, mut from) = (BTreeSet::new(), String::new());
    for line in l.lines() {
        if let Some(t) = line.trim_start().strip_prefix("|-> ") {
            if from.starts_with(&format!("{SWAP_OUT}:")) { out.insert((from.clone(), t.trim().to_string())); }
        } else if !line.starts_with(' ') { from = line.trim().to_string() }
    }
    out
}
fn sync_links(cfg: &Config) {
    let inputs = run("pw-link", &["-i"]);
    let mut want = BTreeSet::new();
    for sp in &cfg.speakers {
        if let Some([l, r]) = ports_for(sp, &inputs) {
            want.insert((format!("{SWAP_OUT}:output_FL"), l));
            want.insert((format!("{SWAP_OUT}:output_FR"), r));
        }
    }
    let have = parse_links(&run("pw-link", &["-l"]));
    for (a, b) in want.difference(&have) { let _ = Command::new("pw-link").args(["-P", a, b]).output(); }
    for (a, b) in have.difference(&want) { let _ = Command::new("pw-link").args(["-d", a, b]).output(); }
}

// ---------------------------------------------------------------- monitors that went silent while asleep
// A monitor can drop its audio when the screen sleeps. An output that stayed open through that keeps "playing" into
// nothing after the wake-up; closing and re-opening just that output brings the sound back (no PipeWire restart).
/// Give the monitors this long after waking before their outputs are re-opened.
const WAKE_SETTLE: Duration = Duration::from_secs(4);

fn is_monitor(sink: &str) -> bool { sink.starts_with("alsa_output.") && (sink.contains(".pro-output-") || sink.contains("hdmi")) }
/// Connector -> is that screen asleep? For desktops without KDE's signal (screenwake.rs).
fn screens() -> BTreeMap<String, bool> {
    fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().filter_map(|e| {
        let read = |f: &str| fs::read_to_string(e.path().join(f)).ok();
        if read("status")?.trim() != "connected" { return None }
        Some((e.file_name().to_string_lossy().into_owned(), read("dpms")?.trim() != "On"))
    }).collect()
}
fn woke(before: &BTreeMap<String, bool>, now: &BTreeMap<String, bool>) -> bool {
    now.iter().any(|(c, asleep)| !asleep && before.get(c) == Some(&true))
}
/// Runs on the engine thread only, so the lowered volume is never mistaken for the user's own level.
fn reopen_monitors(cfg: &Config) {
    let sinks = list("sinks");
    let mons: Vec<&str> = sinks.iter().map(|v| s(v, "name")).filter(|n| is_monitor(n) && cfg.speakers.iter().any(|x| x == n)).collect();
    if mons.is_empty() { return }
    let level = || list("sinks").iter().find(|v| s(v, "name") == SWAP).and_then(volume_of);
    let vol = level().unwrap_or(cfg.volume);
    eprintln!("audio swap: re-opening {} monitor output(s)", mons.len());
    // quiet first: the sound can come back much louder than expected
    let mut set = vol / 4;
    set_volume(set);
    let suspend = |on: &str| for m in &mons { let _ = Command::new("pactl").args(["suspend-sink", m, on]).output(); };
    suspend("1");
    sleep(Duration::from_secs(2));
    suspend("0");
    sleep(Duration::from_secs(1));
    for step in 2..=4 {
        if level().is_some_and(|v| v != set) { return } // the user changed it meanwhile: theirs wins
        set = vol * step / 4;
        set_volume(set);
        sleep(Duration::from_millis(300));
    }
}

// ---------------------------------------------------------------- engine
pub fn start() {
    crate::screenwake::start(|| {
        let mut e = ENGINE.lock();
        (e.woke, e.kick) = (Some(Instant::now()), true);
        KICK.notify_all();
    });
    std::thread::Builder::new().name("audioswap".into()).spawn(engine).ok();
}
fn engine() {
    let mut sv: Saved = read_json(&saved_path());
    let mut retry = Instant::now();
    let mut late: Option<Instant> = None; // a second tidy-up shortly after the headset came back
    let mut screen = screens();
    let mut wake: Option<Instant> = None;
    sleep(Duration::from_secs(2));
    loop {
        let (cfg, asked, woken) = { let mut e = ENGINE.lock(); (e.cfg.clone(), e.reopen, e.woke.take()) };
        let now = screens();
        if woke(&screen, &now) { wake = Some(Instant::now()); }
        if woken.is_some() { wake = woken; }
        screen = now;
        let before = sv.clone();
        if !cfg.enabled {
            if sv.away { to_home(&cfg, &mut sv, true); }
            if chain_up() { chain_stop(); }
            let mut e = ENGINE.lock();
            e.headset = Headset::Unknown;
            e.error.clear();
        } else {
            let mut err = String::new();
            if !chain_up() && Instant::now() >= retry {
                if let Err(e) = chain_start(&cfg) { err = e; retry = Instant::now() + Duration::from_secs(30); }
            }
            let up = chain_up();
            if up { sync_links(&cfg); }
            let mut hs = headset_state();
            if hs == Headset::Off && !sv.away && cfg.mode == "auto" {
                sleep(Duration::from_secs(1)); // be sure: not just a radio blip
                hs = headset_state();
            }
            let want = match cfg.mode.as_str() {
                "speakers" => true,
                "headset" => false,
                _ => match hs { Headset::Off => true, Headset::On => false, Headset::Unknown => sv.away },
            } && !cfg.speakers.is_empty() && up;
            if want && !sv.away {
                to_away(&cfg, &mut sv, true);
                late = None;
            } else if !want && sv.away {
                if hs == Headset::On { sleep(Duration::from_millis(1500)); } // let it finish connecting
                to_home(&cfg, &mut sv, true);
                late = Some(Instant::now());
            } else if sv.away {
                to_away(&cfg, &mut sv, false);
            } else {
                let fresh = late.is_some_and(|t| t.elapsed() < Duration::from_secs(8));
                to_home(&cfg, &mut sv, fresh);
                if !fresh { late = None; }
            }
            if up && (asked || wake.is_some_and(|t| t.elapsed() >= WAKE_SETTLE)) {
                reopen_monitors(&cfg);
                wake = None;
            }
            // remember the level set with the volume keys
            if up {
                let v = list("sinks").iter().find(|x| s(x, "name") == SWAP).and_then(volume_of);
                let mut e = ENGINE.lock();
                if let Some(v) = v.filter(|v| *v != e.cfg.volume && e.cfg.volume == cfg.volume) {
                    e.cfg.volume = v;
                    write_json(&cfg_path(), &e.cfg);
                }
            }
            let mut e = ENGINE.lock();
            e.headset = hs;
            if up { e.error.clear() } else if !err.is_empty() { e.error = err }
        }
        if sv != before { write_json(&saved_path(), &sv); }
        let mut e = ENGINE.lock();
        e.away = sv.away;
        if asked { e.reopen = false; }
        if !e.kick {
            let secs = if !cfg.enabled { 3600 } else if sv.away || wake.is_some() || late.is_some() { 3 } else { 6 };
            KICK.wait_for(&mut e, Duration::from_secs(secs));
        }
        e.kick = false;
    }
}

// ---------------------------------------------------------------- commands
/// False when the sound card knows nothing is plugged into that jack.
fn plugged(sink: &Value) -> bool {
    let port = s(sink, "active_port");
    !sink["ports"].as_array().into_iter().flatten().any(|p| s(p, "name") == port && s(p, "availability") == "not available")
}
/// Graphics cards with more monitors that can play sound than their current profile offers: a card's normal profiles
/// drive one monitor at a time, "pro-audio" all of them. Only cards with nothing but HDMI/DP outputs.
/// Returns (card, current profile, names of its monitors).
fn hidden_monitors(cards: &[Value]) -> Vec<(String, String, Vec<String>)> {
    cards.iter().filter_map(|c| {
        let ports = c["ports"].as_object()?;
        let active = s(c, "active_profile");
        if ports.is_empty() || active == "pro-audio" || c["profiles"].get("pro-audio").is_none() || !ports.keys().all(|k| k.contains("hdmi")) { return None }
        let mons: Vec<String> = ports.values().filter(|p| s(p, "availability") == "available")
            .map(|p| p["properties"]["device.product.name"].as_str().unwrap_or("Monitor").to_string()).collect();
        let shown = usize::from(active != "off" && !active.is_empty());
        (mons.len() > shown).then(|| (s(c, "name").to_string(), active.to_string(), mons))
    }).collect()
}
fn speaker_list(cfg: &Config, sinks: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    for v in sinks {
        let name = s(v, "name");
        if !(name.starts_with("alsa_output.") || name.starts_with("bluez_output.")) || name.contains(NEEDLE) { continue }
        let nick = s(&v["properties"], "node.nick");
        // HDMI/DP outputs carry the monitor's name in the nick; "HDMI 3" = no monitor on that connector
        let hdmi = name.contains(".pro-output-") || name.contains("hdmi");
        if hdmi && nick.strip_prefix("HDMI ").is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())) && !cfg.speakers.iter().any(|x| x == name) { continue }
        let base = if hdmi && !nick.is_empty() { nick } else { s(v, "description") };
        out.push(json!({ "name": name, "label": base, "kind": if hdmi { "Monitor" } else { "Speakers" }, "plugged": plugged(v), "volume": volume_of(v).unwrap_or(100), "on": cfg.speakers.iter().any(|x| x == name), "present": true }));
    }
    for sp in cfg.speakers.iter().filter(|sp| !sinks.iter().any(|v| s(v, "name") == sp.as_str())) {
        out.push(json!({ "name": sp, "label": sp, "kind": "Not connected", "volume": 0, "on": true, "present": false, "plugged": false }));
    }
    // two monitors of the same model: number them
    let labels: Vec<String> = out.iter().map(|o| s(o, "label").to_string()).collect();
    for (i, o) in out.iter_mut().enumerate() {
        let own = cfg.names.get(s(o, "name")).filter(|n| !n.is_empty()).cloned();
        let label = own.unwrap_or_else(|| if labels.iter().filter(|l| **l == labels[i]).count() > 1 {
            format!("{} ({})", labels[i], labels[..=i].iter().filter(|l| **l == labels[i]).count())
        } else { labels[i].clone() });
        o["model"] = json!(labels[i]);
        o["label"] = json!(label);
    }
    out.sort_by_key(|o| s(o, "kind") != "Monitor");
    out
}

#[tauri::command]
pub async fn swap_get() -> Result<Value, String> {
    crate::blocking(|| {
        let (cfg, hs, away, error) = { let e = ENGINE.lock(); (e.cfg.clone(), e.headset, e.away, e.error.clone()) };
        let sinks = list("sinks");
        let mut mics: Vec<Value> = list("sources").iter()
            .filter(|v| { let n = s(v, "name"); (n.starts_with("alsa_input.") || n.starts_with("bluez_input.")) && !n.contains(NEEDLE) })
            .map(|v| json!({ "name": s(v, "name"), "label": s(v, "description") })).collect();
        if !cfg.mic.is_empty() && !mics.iter().any(|m| s(m, "name") == cfg.mic) { mics.push(json!({ "name": cfg.mic, "label": format!("{} (not connected)", cfg.mic) })) }
        Ok(json!({ "speakers": speaker_list(&cfg, &sinks), "mics": mics, "cfg": cfg, "away": away, "error": error,
                   "hidden": hidden_monitors(&list("cards")).into_iter().flat_map(|h| h.2).collect::<Vec<_>>(),
                   "headset": match hs { Headset::On => "on", Headset::Off => "off", Headset::Unknown => "unknown" } }))
    }).await
}
/// Short text that changes whenever the page should redraw itself.
#[tauri::command]
pub fn swap_state() -> String {
    let e = ENGINE.lock();
    format!("{:?}{}{}{}", e.headset, e.away, e.cfg.volume, e.error)
}
/// Change any of the settings: { enabled, mode, speakers, mic, boost, volume, names }
#[tauri::command]
pub async fn swap_set(patch: Value) -> Result<(), String> {
    crate::blocking(move || {
        let (old, new) = {
            let mut e = ENGINE.lock();
            let old = e.cfg.clone();
            let mut v = serde_json::to_value(&old).map_err(|x| x.to_string())?;
            for (k, x) in patch.as_object().ok_or("bad settings")? { v[k] = x.clone(); }
            let mut new: Config = serde_json::from_value(v).map_err(|x| x.to_string())?;
            new.boost = new.boost.clamp(0.0, 100.0);
            new.volume = new.volume.min(100);
            if new.enabled && new.speakers.is_empty() { return Err("Pick at least one speaker first.".into()) }
            write_json(&cfg_path(), &new);
            e.cfg = new.clone();
            (old, new)
        };
        // sliders act at once; the rest is the engine's job
        if new.volume != old.volume { set_volume(new.volume); }
        if new.boost != old.boost { set_boost(new.boost); }
        if new.enabled != old.enabled || new.mode != old.mode || new.speakers != old.speakers || new.mic != old.mic {
            if old.mic != new.mic && ENGINE.lock().away { remic(&old.mic, &new.mic); }
            ENGINE.lock().kick = true;
            KICK.notify_all();
        }
        Ok(())
    }).await
}
/// Rescan button: relink the speakers right away (the page reads the device lists itself).
#[tauri::command]
pub fn swap_rescan() {
    ENGINE.lock().kick = true;
    KICK.notify_all();
}
/// "Fix silent monitors": returns when the outputs are open again.
#[tauri::command]
pub async fn swap_fix_monitors() -> Result<(), String> {
    crate::blocking(|| {
        {
            let mut e = ENGINE.lock();
            if !e.cfg.enabled { return Err("Switch Audio Swap on first.".into()) }
            if !e.cfg.speakers.iter().any(|x| is_monitor(x)) { return Err("No monitor is ticked.".into()) }
            (e.reopen, e.kick) = (true, true);
        }
        KICK.notify_all();
        for _ in 0..150 {
            sleep(Duration::from_millis(100));
            let e = ENGINE.lock();
            if !e.reopen { return if e.error.is_empty() { Ok(()) } else { Err(e.error.clone()) } }
        }
        Err("The monitors did not answer in time.".into())
    }).await
}
/// "Show all monitors" (on) / its undo. Live profile change; only sound on that graphics card blips.
#[tauri::command]
pub async fn swap_monitors(on: bool) -> Result<(), String> {
    crate::blocking(move || {
        let todo: Vec<(String, String)> = if on {
            hidden_monitors(&list("cards")).into_iter().map(|h| (h.0, h.1)).collect()
        } else {
            ENGINE.lock().cfg.cards.clone().into_iter().collect()
        };
        for (card, before) in todo {
            let ok = Command::new("pactl").args(["set-card-profile", &card, if on { "pro-audio" } else { &before }]).status().map(|x| x.success()).unwrap_or(false);
            if !ok { return Err("Could not change the graphics card's sound profile.".into()) }
            sleep(Duration::from_millis(1200));
            // the card's outputs have new names now: forget ticked ones that are gone
            let have: BTreeSet<String> = devices(Kind::Sink).into_values().collect();
            let id = card.trim_start_matches("alsa_card.").to_string();
            let mut e = ENGINE.lock();
            e.cfg.speakers.retain(|x| !x.contains(&id) || have.contains(x));
            if on { e.cfg.cards.insert(card, before); } else { e.cfg.cards.remove(&card); }
            write_json(&cfg_path(), &e.cfg);
        }
        swap_rescan();
        Ok(())
    }).await
}
/// Another mic was picked while swapped: take the streams we moved along.
fn remic(old: &str, new: &str) {
    if old.is_empty() || new.is_empty() { return }
    let moved = read_json::<Saved>(&saved_path()).sources;
    let m = stream_list(Kind::Source, &devices(Kind::Source)).into_iter().filter(|x| x.dev == old && moved.contains_key(&x.key)).map(|x| (x.index, new.to_string())).collect();
    apply_moves(Kind::Source, m);
    if default_dev(Kind::Source) == old { set_default(Kind::Source, new); }
}
fn known_speaker(name: &str) -> Result<(), String> {
    if list("sinks").iter().any(|v| s(v, "name") == name) { Ok(()) } else { Err("That speaker is not connected.".into()) }
}
#[tauri::command]
pub async fn swap_speaker_volume(name: String, value: u32) -> Result<(), String> {
    crate::blocking(move || {
        known_speaker(&name)?;
        let _ = Command::new("pactl").args(["set-sink-volume", &name, &format!("{}%", value.min(100))]).output();
        Ok(())
    }).await
}
/// "Which one is this?": a short two-note chime on one speaker.
#[tauri::command]
pub async fn swap_test(name: String) -> Result<(), String> {
    crate::blocking(move || {
        known_speaker(&name)?;
        let f = dirs::cache_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join("razerctl/chime.wav");
        fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&f, chime()).map_err(|e| e.to_string())?;
        let st = Command::new("pw-play").args(["--target", &name]).arg(&f).status().map_err(|e| format!("pw-play: {e}"))?;
        if st.success() { Ok(()) } else { Err("Could not play on that speaker.".into()) }
    }).await
}
fn chime() -> Vec<u8> {
    const SR: u32 = 48000;
    let mut pcm: Vec<u8> = vec![0; SR as usize / 5 * 2]; // 0.2 s of silence: monitors swallow the first moment
    for (hz, secs) in [(660.0, 0.25), (880.0, 0.45)] {
        let n = (SR as f64 * secs) as usize;
        for i in 0..n {
            let t = i as f64 / SR as f64;
            let env = (t / 0.01).min(1.0) * (-t * 5.0).exp() * ((n - i) as f64 / 480.0).min(1.0);
            pcm.extend((((t * hz * std::f64::consts::TAU).sin() * env * 0.35 * 32767.0) as i16).to_le_bytes());
        }
    }
    let mut w = b"RIFF".to_vec();
    w.extend((36 + pcm.len() as u32).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    for x in [1u16, 1] { w.extend(x.to_le_bytes()) }
    for x in [SR, SR * 2] { w.extend(x.to_le_bytes()) }
    for x in [2u16, 16] { w.extend(x.to_le_bytes()) }
    w.extend(b"data");
    w.extend((pcm.len() as u32).to_le_bytes());
    w.extend(pcm);
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    const GAME: &str = "alsa_output.usb-Razer_Inc_BlackShark_V3_Pro_0000000000000000-00.stereo-game";
    const CHAT: &str = "alsa_output.usb-Razer_Inc_BlackShark_V3_Pro_0000000000000000-00.stereo-chat";
    fn st(index: u64, key: &str, dev: &str, pinned: bool) -> Stream { Stream { index, key: key.into(), dev: dev.into(), pinned, wants_headset: false } }
    fn have(v: &[&str]) -> BTreeSet<String> { v.iter().map(|x| x.to_string()).collect() }

    #[test]
    fn round_trip_restores_spatial_audio_and_chat() {
        let mut m = BTreeMap::new();
        let a = plan_away(Kind::Sink, &[st(1, "Firefox", crate::THX_SINK, true), st(2, "loop", CHAT, true), st(3, "Other", "alsa_output.usb-dac", false)], SWAP, &mut m);
        assert_eq!(a, vec![(1, SWAP.into()), (2, SWAP.into())]);
        // a new app while swapped, and one that was pinned to the swap sink by hand
        plan_away(Kind::Sink, &[st(4, "Game", SWAP, false), st(5, "Pinned", SWAP, true)], SWAP, &mut m);
        assert!(m.contains_key("Game") && !m.contains_key("Pinned"));
        // set-default already dragged Firefox to the plain headset output
        let h = plan_home(&[st(1, "Firefox", GAME, false), st(2, "loop", SWAP, true), st(4, "Game", GAME, false)], &have(&[GAME, CHAT, SWAP, crate::THX_SINK]), SWAP, GAME, true, &mut m);
        assert_eq!(h, vec![(1, crate::THX_SINK.into()), (2, CHAT.into()), (4, crate::THX_SINK.into())]);
        assert!(m.is_empty());
    }
    #[test]
    fn waits_for_the_headset_to_reappear_and_for_closed_apps() {
        let mut m: BTreeMap<String, String> = [("A".into(), CHAT.into()), ("Closed".into(), GAME.into())].into();
        let h = plan_home(&[st(1, "A", SWAP, true)], &have(&[SWAP]), SWAP, "x", true, &mut m);
        assert!(h.is_empty() && m.len() == 2);
        // much later the closed app opens on the swap sink (WirePlumber remembered it): bring it back
        let h = plan_home(&[st(9, "Closed", SWAP, true)], &have(&[SWAP, GAME]), SWAP, GAME, false, &mut m);
        assert_eq!(h, vec![(9, GAME.into())]);
    }
    #[test]
    fn other_mics_users_are_left_alone() {
        let mut m = BTreeMap::new();
        assert!(plan_away(Kind::Source, &[st(1, "recorder", "alsa_input.usb-mic", true), st(2, "r2", "alsa_input.usb-mic", false)], "alsa_input.usb-mic", &mut m).is_empty());
        assert!(m.is_empty());
    }
    #[test]
    fn new_streams_remembered_on_the_speakers_come_back() {
        let h: BTreeMap<String, String> = [("Chrome".into(), crate::THX_SINK.into())].into();
        let hv = have(&[SWAP, GAME, crate::THX_SINK]);
        assert_eq!(plan_strays(Kind::Sink, &[st(1, "Chrome", SWAP, false), st(2, "New", SWAP, true), st(3, "Ok", GAME, false)], &hv, SWAP, GAME, &h),
                   vec![(1, crate::THX_SINK.into()), (2, GAME.into())]);
        // the swap mic: a recorder that asked for it stays
        let m: BTreeMap<String, String> = [("Chrome".into(), "headset".into())].into();
        assert_eq!(plan_strays(Kind::Source, &[st(1, "parecord", "mic", true), st(2, "x", "mic", false), st(3, "Chrome", "mic", false)], &have(&["mic", "headset"]), "mic", "headset", &m),
                   vec![(3, "headset".into())]);
    }
    #[test]
    fn a_mic_stream_stuck_on_the_swap_mic_is_retried() {
        let mic = "alsa_input.usb-Razer_Inc_BlackShark_V3_Pro_0000000000000000-00.mono-chat";
        assert!(is_headset(Kind::Source, mic));
        let homes: BTreeMap<String, String> = [("discord_mic".into(), mic.into()), ("rec".into(), mic.into())].into();
        let stuck = [Stream { wants_headset: true, ..st(1, "discord_mic", "mic", true) }, st(2, "rec", "mic", true)];
        // brought back every round until it sticks; the one that asked for the swap mic stays
        for _ in 0..2 { assert_eq!(plan_strays(Kind::Source, &stuck, &have(&["mic", mic]), "mic", mic, &homes), vec![(1, mic.into())]); }
        // headset gone: nothing to move to but the default, never to the swap mic itself
        assert!(plan_strays(Kind::Source, &stuck, &have(&["mic"]), "mic", "mic", &homes).is_empty());
    }
    #[test]
    fn default_changes_only_if_it_was_the_headset() {
        let mut was = "old".to_string();
        assert!(!plan_default(Kind::Sink, "desk_speakers", SWAP, true, &mut was));
        assert_eq!(was, "");
        assert!(plan_default(Kind::Sink, GAME, SWAP, true, &mut was));
        assert_eq!(was, GAME);
        assert!(!plan_default(Kind::Sink, SWAP, SWAP, false, &mut was));
        assert_eq!(was, GAME);
        // the swap mic already is the user's default: nothing to change, nothing to restore
        let mut was = "headset".to_string();
        assert!(!plan_default(Kind::Source, "mic", "mic", true, &mut was));
        assert_eq!(was, "");
    }
    #[test]
    fn finds_hidden_monitors() {
        let card = |profile: &str, extra: &str| json!({ "name": "alsa_card.pci-1", "active_profile": profile, "profiles": { "off": {}, "pro-audio": {} },
            "ports": { "hdmi-output-0": { "availability": "available", "properties": { "device.product.name": "A" } }, "hdmi-output-1": { "availability": "available", "properties": {} },
                       "hdmi-output-2": { "availability": "not available" }, extra: { "availability": "available", "properties": {} } } });
        let h = hidden_monitors(&[card("output:hdmi-stereo", "hdmi-output-1")]);
        assert_eq!(h[0].2, vec!["A", "Monitor"]);
        assert!(hidden_monitors(&[card("pro-audio", "hdmi-output-1")]).is_empty());
        // a mainboard card with analog jacks too: Pro Audio would rearrange those, so leave it
        assert!(hidden_monitors(&[card("output:hdmi-stereo", "analog-output")]).is_empty());
        let one = json!({ "name": "c", "active_profile": "output:hdmi-stereo", "profiles": { "pro-audio": {} }, "ports": { "hdmi-output-0": { "availability": "available" } } });
        assert!(hidden_monitors(&[one]).is_empty());
    }
    #[test]
    fn only_a_screen_that_slept_counts_as_waking() {
        let m = |v: &[(&str, bool)]| v.iter().map(|(c, a)| (c.to_string(), *a)).collect::<BTreeMap<_, _>>();
        assert!(woke(&m(&[("DP-1", true), ("DP-2", false)]), &m(&[("DP-1", false), ("DP-2", false)])));
        assert!(!woke(&m(&[("DP-1", false)]), &m(&[("DP-1", false)])));
        assert!(!woke(&m(&[("DP-1", false)]), &m(&[("DP-1", true)])));
        assert!(!woke(&m(&[("DP-1", true)]), &m(&[("DP-1", true)])));
        assert!(!woke(&m(&[]), &m(&[("DP-3", false)])));
        assert!(is_monitor("alsa_output.pci-0000_01_00.1.pro-output-3") && is_monitor("alsa_output.pci-0000_01_00.1.hdmi-stereo"));
        assert!(!is_monitor("alsa_output.usb-dac.analog-stereo") && !is_monitor(GAME));
    }
    #[test]
    fn ports_and_links() {
        let i = "a:playback_FL\na:playback_FR\na:playback_FC\np:playback_AUX0\np:playback_AUX1\nm:playback_MONO\n";
        assert_eq!(ports_for("a", i).unwrap()[1], "a:playback_FR");
        assert_eq!(ports_for("p", i).unwrap()[0], "p:playback_AUX0");
        assert_eq!(ports_for("m", i).unwrap()[1], "m:playback_MONO");
        assert!(ports_for("x", i).is_none());
        let l = format!("{SWAP_OUT}:output_FL\n  |-> a:playback_FL\n  |-> p:playback_AUX0\nother:output_FL\n  |-> a:playback_FL\na:playback_FL\n  |<- {SWAP_OUT}:output_FL\n");
        assert_eq!(parse_links(&l).len(), 2);
    }
}
