// "Volume wheel controls game and chat": the volume wheel and volume keys only change the default output, which is the
// headset's Game output, so Discord on the Chat output stays put. When on, Chat copies every Game volume or mute change.
// The headset's game/chat balance is separate and keeps working.
//
// Never set Chat's own volume or mute: PipeWire's usb-gaming-headset profile drives both outputs with the same headset
// control (PCM,1), and that one is Game's. Changing Chat would move or mute Game, and Chat itself wouldn't get quieter.
// The level is applied to Chat in software instead (softVolumes on its sink). PipeWire can reset that when a volume
// changes, so the real value is checked on every sink event.
//
// On by default. ~/.config/razerctl/chat_follow_off exists = switched off.

use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock},
    thread::{self, sleep, Thread},
    time::Duration,
};

const NORM: f64 = 65536.0; // PulseAudio's 100%

static WORKER: OnceLock<Thread> = OnceLock::new();
static SUB: Mutex<Option<Child>> = Mutex::new(None);

fn flag() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join("razerctl/chat_follow_off")
}

#[tauri::command]
pub fn chat_follow_get() -> bool {
    !flag().exists()
}

#[tauri::command]
pub async fn chat_follow_set(on: bool) -> Result<(), String> {
    let p = flag();
    if !on {
        fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&p, "1").map_err(|e| e.to_string())?;
    } else if p.exists() {
        fs::remove_file(&p).map_err(|e| e.to_string())?;
    }
    if !on {
        if let Some(c) = SUB.lock().unwrap().as_mut() {
            let _ = c.kill(); // ends the worker's read
        }
    }
    if !on {
        sync(false);
    }
    if let Some(t) = WORKER.get() {
        t.unpark();
    }
    Ok(())
}

#[derive(Clone, PartialEq, Debug)]
struct Level {
    id: u64,
    volume: u32,
    mute: bool,
}

/// What Chat should be, or None when sound isn't going to the headset's Game output.
/// Spatial Audio and Audio Enhancement put their own output in front of Game; the wheel then moves that one, so both count.
fn wanted(sinks: &Value, default: &str) -> Option<Level> {
    let all = sinks.as_array()?;
    let name = |s: &Value| s["name"].as_str().unwrap_or("").to_string();
    let vol = |s: &Value| s["volume"].as_object().and_then(|m| m.values().filter_map(|c| c["value"].as_u64()).max()).unwrap_or(NORM as u64) as f64 / NORM;
    let muted = |s: &Value| s["mute"].as_bool().unwrap_or(false);

    let is_razer = |n: &str| n.starts_with("alsa_output.") && n.to_lowercase().contains("razer");
    let chat = all.iter().map(name).find(|n| is_razer(n) && n.rsplit('.').next().unwrap_or("").contains("chat"))?;
    let base = &chat[..=chat.rfind('.')?];
    let game = all.iter().find(|s| name(s).starts_with(base) && name(s) != chat)?;

    let (mut v, mut m) = (vol(game), muted(game));
    if name(game) != default {
        if !["effect_input.razerctl-thx", "effect_input.lynapse-thx", "razerctl_game_enhanced"].contains(&default) {
            return None;
        }
        let front = all.iter().find(|s| name(s) == default)?;
        v *= vol(front);
        m |= muted(front);
    }
    let c = all.iter().find(|s| name(s) == chat)?;
    let id = c["properties"]["object.id"].as_str()?.parse().ok()?;
    Some(Level { id, volume: (v * NORM).round() as u32, mute: m })
}

fn pactl(args: &[&str]) -> Option<String> {
    let o = Command::new("pactl").env("LC_ALL", "C.UTF-8").args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Linear gain for a volume (the percent scale is cubic).
fn gain(volume: u32) -> f64 {
    (volume as f64 / NORM).powi(3)
}

fn soft_get(id: u64) -> Option<f64> {
    let o = Command::new("pw-dump").arg(id.to_string()).output().ok()?;
    let v: Value = serde_json::from_slice(&o.stdout).ok()?;
    let node = v.as_array()?.iter().find(|n| n["id"].as_u64() == Some(id))?;
    node["info"]["params"]["Props"].as_array()?.iter().find_map(|p| p["softVolumes"][0].as_f64())
}

fn soft_set(id: u64, g: f64) {
    let _ = Command::new("pw-cli").args(["set-param", &id.to_string(), "Props", &format!("{{ softVolumes: [ {g:.6}, {g:.6} ] }}")]).output();
}

fn sync(follow: bool) {
    let Some(sinks) = pactl(&["-f", "json", "list", "sinks"]).and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return };
    let Some(default) = pactl(&["get-default-sink"]) else { return };
    let Some(l) = wanted(&sinks, default.trim()) else { return };
    if !follow {
        soft_set(l.id, 1.0);
        return;
    }
    let g = if l.mute { 0.0 } else { gain(l.volume) };
    if soft_get(l.id).is_none_or(|cur| (cur - g).abs() > g * 0.005 + 1e-6) {
        soft_set(l.id, g);
    }
}

pub fn start() {
    let h = thread::spawn(|| loop {
        if !chat_follow_get() {
            thread::park();
            continue;
        }
        let Ok(mut child) = Command::new("pactl").env("LC_ALL", "C.UTF-8").arg("subscribe").stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
            sleep(Duration::from_secs(10));
            continue;
        };
        let mut out = child.stdout.take().unwrap();
        *SUB.lock().unwrap() = Some(child);
        if chat_follow_get() {
            sync(true);
        }
        let mut buf = [0u8; 8192];
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 || !chat_follow_get() {
                break;
            }
            let t = String::from_utf8_lossy(&buf[..n]);
            // "sink #" leaves out "sink-input #", which fires all the time; "server" = default output changed
            if t.contains(" sink #") || t.contains(" server") {
                sleep(Duration::from_millis(25)); // a wheel turn is a burst; the next read takes the rest in one go
                sync(true);
            }
        }
        if let Some(mut c) = SUB.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if chat_follow_get() {
            sleep(Duration::from_secs(2)); // sound server went away
        }
    });
    let _ = WORKER.set(h.thread().clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const G: &str = "alsa_output.usb-Razer_Inc_BlackShark_V3_Pro_0-00.stereo-game";
    const C: &str = "alsa_output.usb-Razer_Inc_BlackShark_V3_Pro_0-00.stereo-chat";

    fn sink(n: &str, v: u32, m: bool) -> Value {
        json!({ "name": n, "mute": m, "properties": { "object.id": "7" }, "volume": { "front-left": { "value": v }, "front-right": { "value": v } } })
    }

    #[test]
    fn follows_game() {
        let s = json!([sink(C, 65536, false), sink(G, 32768, true)]);
        let l = wanted(&s, G).unwrap();
        assert_eq!((l.id, l.volume, l.mute), (7, 32768, true));
        assert!((gain(32768) - 0.125).abs() < 1e-9);
    }

    #[test]
    fn follows_the_output_in_front_of_game() {
        let s = json!([sink(G, 65536, false), sink(C, 65536, false), sink("effect_input.razerctl-thx", 32768, false)]);
        assert_eq!(wanted(&s, "effect_input.razerctl-thx").unwrap().volume, 32768);
    }

    #[test]
    fn leaves_chat_alone_when_sound_is_elsewhere() {
        let s = json!([sink(G, 1000, false), sink(C, 65536, false), sink("lynapse_swap", 32768, false)]);
        assert_eq!(wanted(&s, "lynapse_swap"), None);
        assert_eq!(wanted(&json!([sink("lynapse_swap", 1, false)]), "lynapse_swap"), None);
    }
}
