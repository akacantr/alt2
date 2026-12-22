use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN,
};

pub const MOD_CONTROL: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_WIN: u8 = 8;
pub const MOD_DOUBLE_TAP: u8 = 16;
pub const DOUBLE_ALT: u32 = 0;
pub const DISABLED_SHORTCUT: u32 = u32::MAX;

#[cfg(test)]
const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(450);
const MAX_HOLD: Duration = Duration::from_millis(350);
const POLL_INTERVAL: Duration = Duration::from_millis(8);

#[derive(Default)]
struct KeyEdgeDetector {
    previous_down: bool,
}

impl KeyEdgeDetector {
    fn update(&mut self, key_down: bool, modifiers_match: bool) -> bool {
        let triggered = key_down && !self.previous_down && modifiers_match;
        self.previous_down = key_down;
        triggered
    }
}

#[derive(Default)]
struct TapDetector {
    down_since: Option<Instant>,
    dirty: bool,
    last_tap: Option<Instant>,
}

impl TapDetector {
    fn update(
        &mut self,
        alt_down: bool,
        another_key_down: bool,
        now: Instant,
        double_tap_window: Duration,
    ) -> bool {
        if alt_down {
            if self.down_since.is_none() {
                self.down_since = Some(now);
                self.dirty = another_key_down;
            } else if another_key_down {
                self.dirty = true;
            }
            return false;
        }

        let Some(down_since) = self.down_since.take() else {
            if self
                .last_tap
                .is_some_and(|last| now.duration_since(last) > double_tap_window)
            {
                self.last_tap = None;
            }
            return false;
        };

        let clean_tap = !self.dirty && now.duration_since(down_since) <= MAX_HOLD;
        self.dirty = false;
        if !clean_tap {
            self.last_tap = None;
            return false;
        }

        match self.last_tap.take() {
            Some(last) if now.duration_since(last) <= double_tap_window => true,
            _ => {
                self.last_tap = Some(now);
                false
            }
        }
    }
}

#[allow(dead_code)]
pub fn encode_shortcut(virtual_key: u16, modifiers: u8) -> u32 {
    ((modifiers as u32) << 16) | virtual_key as u32
}

pub fn spawn_shortcut_monitor<F: FnMut() + Send + 'static>(
    shortcut: Arc<AtomicU32>,
    enabled: Arc<AtomicBool>,
    double_tap_window_ms: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    mut on_trigger: F,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("alt2-global-shortcut".into())
        .spawn(move || {
            let mut detector = TapDetector::default();
            let mut current_shortcut = shortcut.load(Ordering::Relaxed);
            let mut edge_detector = KeyEdgeDetector::default();
            while !stop.load(Ordering::Acquire) {
                if !enabled.load(Ordering::Acquire) {
                    detector = TapDetector::default();
                    edge_detector = KeyEdgeDetector::default();
                    thread::sleep(POLL_INTERVAL);
                    continue;
                }
                let tap_window = Duration::from_millis(
                    double_tap_window_ms
                        .load(Ordering::Relaxed)
                        .clamp(150, 1000) as u64,
                );
                let configured = shortcut.load(Ordering::Relaxed);
                if configured != current_shortcut {
                    current_shortcut = configured;
                    detector = TapDetector::default();
                    let virtual_key = (current_shortcut & 0xFFFF) as u16;
                    edge_detector = KeyEdgeDetector {
                        previous_down: key_down(virtual_key),
                    };
                }

                if current_shortcut == DISABLED_SHORTCUT {
                    edge_detector = KeyEdgeDetector::default();
                } else if current_shortcut == DOUBLE_ALT {
                    let alt_down = key_down(VK_LMENU) || key_down(VK_RMENU);
                    let another_key_down = alt_down && any_other_key_down();
                    if detector.update(alt_down, another_key_down, Instant::now(), tap_window) {
                        // Wait briefly until both Alt keys are physically released so no
                        // stray Alt state leaks into the newly focused Quick Bar window.
                        let wait_start = Instant::now();
                        while (key_down(VK_LMENU) || key_down(VK_RMENU))
                            && wait_start.elapsed() < Duration::from_millis(80)
                        {
                            thread::sleep(Duration::from_millis(4));
                        }
                        on_trigger();
                    }
                } else {
                    let virtual_key = (current_shortcut & 0xFFFF) as u16;
                    let modifiers = ((current_shortcut >> 16) & 0x1F) as u8;
                    let active_modifiers = active_modifiers_excluding(virtual_key);
                    if modifiers & MOD_DOUBLE_TAP != 0 {
                        let modifiers_match = active_modifiers == (modifiers & 0x0F);
                        if detector.update(
                            key_down(virtual_key),
                            any_key_down_excluding(virtual_key) || !modifiers_match,
                            Instant::now(),
                            tap_window,
                        ) {
                            on_trigger();
                        }
                    } else if edge_detector.update(
                        key_down(virtual_key),
                        active_modifiers == (modifiers & 0x0F),
                    ) {
                        on_trigger();
                    }
                }
                thread::sleep(POLL_INTERVAL);
            }
        })
}

fn active_modifiers_excluding(primary_key: u16) -> u8 {
    let mut modifiers = 0;
    // Windows commonly reports AltGr as synthetic Left Ctrl + Right Alt.
    // Do not mistake that synthetic Ctrl state for an extra modifier when
    // Right Alt itself is the configured primary key.
    if primary_key != VK_RMENU
        && ((primary_key != VK_LCONTROL && key_down(VK_LCONTROL))
            || (primary_key != VK_RCONTROL && key_down(VK_RCONTROL)))
    {
        modifiers |= MOD_CONTROL;
    }
    if (primary_key != VK_LMENU && key_down(VK_LMENU))
        || (primary_key != VK_RMENU && key_down(VK_RMENU))
    {
        modifiers |= MOD_ALT;
    }
    if (primary_key != VK_LSHIFT && key_down(VK_LSHIFT))
        || (primary_key != VK_RSHIFT && key_down(VK_RSHIFT))
    {
        modifiers |= MOD_SHIFT;
    }
    if (primary_key != VK_LWIN && key_down(VK_LWIN))
        || (primary_key != VK_RWIN && key_down(VK_RWIN))
    {
        modifiers |= MOD_WIN;
    }
    modifiers
}

fn key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

fn any_other_key_down() -> bool {
    (7..=0xFE).any(|vk| vk != VK_LMENU && vk != VK_RMENU && vk != VK_MENU && key_down(vk))
}

fn any_key_down_excluding(primary: u16) -> bool {
    (7..=0xFE).any(|vk| {
        vk != primary && !matches!(vk, 0x10..=0x12 | 0x5B..=0x5C | 0xA0..=0xA5) && key_down(vk)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(detector: &mut TapDetector, start: Instant) -> bool {
        assert!(!detector.update(true, false, start, DOUBLE_TAP_WINDOW));
        detector.update(
            false,
            false,
            start + Duration::from_millis(50),
            DOUBLE_TAP_WINDOW,
        )
    }

    #[test]
    fn two_clean_taps_trigger_once() {
        let mut detector = TapDetector::default();
        let start = Instant::now();
        assert!(!tap(&mut detector, start));
        assert!(tap(&mut detector, start + Duration::from_millis(150)));
        assert!(!tap(&mut detector, start + Duration::from_millis(300)));
    }

    #[test]
    fn held_or_modified_alt_does_not_trigger() {
        let mut detector = TapDetector::default();
        let start = Instant::now();
        assert!(!detector.update(true, true, start, DOUBLE_TAP_WINDOW));
        assert!(!detector.update(
            false,
            false,
            start + Duration::from_millis(50),
            DOUBLE_TAP_WINDOW
        ));

        assert!(!detector.update(
            true,
            false,
            start + Duration::from_millis(100),
            DOUBLE_TAP_WINDOW
        ));
        assert!(!detector.update(
            false,
            false,
            start + Duration::from_millis(500),
            DOUBLE_TAP_WINDOW
        ));
    }

    #[test]
    fn double_tap_sequence_is_reset_by_an_unmodified_or_interrupted_tap() {
        let mut detector = TapDetector::default();
        let start = Instant::now();

        assert!(!tap(&mut detector, start));
        assert!(!detector.update(
            true,
            true,
            start + Duration::from_millis(100),
            DOUBLE_TAP_WINDOW
        ));
        assert!(!detector.update(
            false,
            false,
            start + Duration::from_millis(140),
            DOUBLE_TAP_WINDOW
        ));
        assert!(!tap(&mut detector, start + Duration::from_millis(200)));
        assert!(tap(&mut detector, start + Duration::from_millis(300)));
    }

    #[test]
    fn double_tap_requires_both_presses_to_keep_the_selected_modifiers() {
        let mut detector = TapDetector::default();
        let start = Instant::now();

        // First press has the expected modifier held.
        assert!(!tap(&mut detector, start));
        // The second press starts without it, so this cannot complete the pair.
        assert!(!detector.update(
            true,
            true,
            start + Duration::from_millis(100),
            DOUBLE_TAP_WINDOW
        ));
        assert!(!detector.update(
            false,
            false,
            start + Duration::from_millis(140),
            DOUBLE_TAP_WINDOW
        ));
        // A fresh pair with the modifier held for both presses succeeds.
        assert!(!tap(&mut detector, start + Duration::from_millis(200)));
        assert!(tap(&mut detector, start + Duration::from_millis(300)));
    }

    #[test]
    fn key_edge_triggers_once_per_press_and_again_after_release() {
        let mut detector = KeyEdgeDetector::default();
        assert!(detector.update(true, true));
        assert!(!detector.update(true, true));
        assert!(!detector.update(false, true));
        assert!(detector.update(true, true));
    }

    #[test]
    fn key_edge_does_not_trigger_when_modifiers_do_not_match() {
        let mut detector = KeyEdgeDetector::default();
        assert!(!detector.update(true, false));
        assert!(!detector.update(true, true));
        assert!(!detector.update(false, true));
        assert!(detector.update(true, true));
    }

    #[test]
    fn shortcut_monitor_stops_and_can_be_joined() {
        let stop = Arc::new(AtomicBool::new(false));
        let enabled = Arc::new(AtomicBool::new(true));
        let window_ms = Arc::new(AtomicU32::new(450));
        let shortcut = Arc::new(AtomicU32::new(DISABLED_SHORTCUT));
        let monitor =
            spawn_shortcut_monitor(shortcut, enabled, window_ms, Arc::clone(&stop), || {}).unwrap();

        stop.store(true, Ordering::Release);
        assert!(monitor.join().is_ok());
    }
}
