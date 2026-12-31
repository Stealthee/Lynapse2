// Tells when the screens wake up, on desktops with KDE's DPMS protocol (KWin). Event driven, so
// even a sleep too short for audioswap.rs to notice by polling /sys/class/drm/*/dpms (used on other desktops) counts, as
// does a monitor that disconnects to sleep. The thread sleeps in the Wayland socket until a screen changes.
use std::collections::BTreeMap;
use wayland_client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_output::WlOutput, wl_registry},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols_plasma::dpms::client::{org_kde_kwin_dpms, org_kde_kwin_dpms_manager};
use org_kde_kwin_dpms::OrgKdeKwinDpms;
use org_kde_kwin_dpms_manager::OrgKdeKwinDpmsManager;

struct State { mgr: OrgKdeKwinDpmsManager, screens: Screens, objs: BTreeMap<u32, (WlOutput, OrgKdeKwinDpms)>, on_wake: fn() }

/// Asleep or not, per output. An output that shows up later counts as waking too: some monitors disconnect to sleep.
#[derive(Default)]
struct Screens { asleep: BTreeMap<u32, bool>, ready: bool }
impl Screens {
    /// `mode` 0 = on, anything else = asleep. True if this screen just woke up.
    fn mode(&mut self, id: u32, mode: u32) -> bool {
        let was = self.asleep.insert(id, mode != 0);
        mode == 0 && was.unwrap_or(self.ready)
    }
}

impl State {
    fn add(&mut self, reg: &wl_registry::WlRegistry, name: u32, qh: &QueueHandle<Self>) {
        let out: WlOutput = reg.bind(name, 1, qh, ());
        let dpms = self.mgr.get(&out, qh, name);
        self.objs.insert(name, (out, dpms));
    }
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(st: &mut Self, reg: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &GlobalListContents, _: &Connection, qh: &QueueHandle<Self>) {
        match ev {
            wl_registry::Event::Global { name, interface, .. } if interface == WlOutput::interface().name => st.add(reg, name, qh),
            wl_registry::Event::GlobalRemove { name } => {
                if let Some((_, dpms)) = st.objs.remove(&name) { dpms.release(); }
                st.screens.asleep.remove(&name);
            }
            _ => {}
        }
    }
}
impl Dispatch<OrgKdeKwinDpms, u32> for State {
    fn event(st: &mut Self, _: &OrgKdeKwinDpms, ev: org_kde_kwin_dpms::Event, id: &u32, _: &Connection, _: &QueueHandle<Self>) {
        if let org_kde_kwin_dpms::Event::Mode { mode } = ev {
            if st.screens.mode(*id, mode) { (st.on_wake)() }
        }
    }
}
wayland_client::delegate_noop!(State: ignore WlOutput);
wayland_client::delegate_noop!(State: ignore OrgKdeKwinDpmsManager);

fn watch(on_wake: fn()) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let mgr = globals.bind(&qh, 1..=1, ())?; // not KDE: ends here
    let mut st = State { mgr, screens: Screens::default(), objs: BTreeMap::new(), on_wake };
    for g in globals.contents().clone_list() {
        if g.interface == WlOutput::interface().name { st.add(globals.registry(), g.name, &qh) }
    }
    queue.roundtrip(&mut st)?;
    st.screens.ready = true;
    loop { queue.blocking_dispatch(&mut st)?; }
}
pub fn start(on_wake: fn()) {
    std::thread::Builder::new().name("screenwake".into()).spawn(move || {
        if let Err(e) = watch(on_wake) { eprintln!("screen wake watch off: {e}") }
    }).ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wakes() {
        let mut s = Screens::default();
        assert!(!s.mode(1, 0) && !s.mode(2, 3)); // the state at the start is not a wake-up
        s.ready = true;
        assert!(!s.mode(1, 3) && !s.mode(1, 3) && s.mode(1, 0) && !s.mode(1, 0));
        assert!(s.mode(2, 0));
        assert!(s.mode(3, 0)); // came back as a new output
        assert!(!s.mode(4, 3) && s.mode(4, 0));
    }
}
