use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN,
};

pub const MOD_CONTROL: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_WIN: u8 = 8;
pub const DOUBLE_ALT: u32 = 0;

const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(450);
const MAX_HOLD: Duration = Duration::from_millis(350);
const POLL_INTERVAL: Duration = Duration::from_millis(8);

#[derive(Default)]
struct TapDetector {
    down_since: Option<Instant>,
    dirty: bool,
    last_tap: Option<Instant>,
}

impl TapDetector {
    fn update(&mut self, alt_down: bool, another_key_down: bool, now: Instant) -> bool {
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
                .is_some_and(|last| now.duration_since(last) > DOUBLE_TAP_WINDOW)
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
            Some(last) if now.duration_since(last) <= DOUBLE_TAP_WINDOW => true,
            _ => {
                self.last_tap = Some(now);
                false
            }
        }
    }
}

pub fn encode_shortcut(virtual_key: u16, modifiers: u8) -> u32 {
    ((modifiers as u32) << 16) | virtual_key as u32
}

pub fn spawn_shortcut_monitor<F: FnMut() + Send + 'static>(
    shortcut: Arc<AtomicU32>,
    mut on_trigger: F,
) {
    thread::spawn(move || {
        let mut detector = TapDetector::default();
        let mut current_shortcut = shortcut.load(Ordering::Relaxed);
        let mut previous_key_down = false;
        loop {
            let configured = shortcut.load(Ordering::Relaxed);
            if configured != current_shortcut {
                current_shortcut = configured;
                detector = TapDetector::default();
                previous_key_down = false;
            }

            if current_shortcut == DOUBLE_ALT {
                let alt_down = key_down(VK_LMENU) || key_down(VK_RMENU);
                let another_key_down = alt_down && any_other_key_down();
                if detector.update(alt_down, another_key_down, Instant::now()) {
                    on_trigger();
                }
            } else {
                let virtual_key = (current_shortcut & 0xFFFF) as u16;
                let modifiers = ((current_shortcut >> 16) & 0x0F) as u8;
                let key_is_down = key_down(virtual_key);
                if key_is_down && !previous_key_down && active_modifiers() == modifiers {
                    on_trigger();
                }
                previous_key_down = key_is_down;
            }
            thread::sleep(POLL_INTERVAL);
        }
    });
}

fn active_modifiers() -> u8 {
    let mut modifiers = 0;
    if key_down(VK_LCONTROL) || key_down(VK_RCONTROL) {
        modifiers |= MOD_CONTROL;
    }
    if key_down(VK_LMENU) || key_down(VK_RMENU) {
        modifiers |= MOD_ALT;
    }
    if key_down(VK_LSHIFT) || key_down(VK_RSHIFT) {
        modifiers |= MOD_SHIFT;
    }
    if key_down(VK_LWIN) || key_down(VK_RWIN) {
        modifiers |= MOD_WIN;
    }
    modifiers
}

fn key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

fn any_other_key_down() -> bool {
    (1..=0xFE).any(|vk| vk != VK_LMENU && vk != VK_RMENU && vk != VK_MENU && key_down(vk))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(detector: &mut TapDetector, start: Instant) -> bool {
        assert!(!detector.update(true, false, start));
        detector.update(false, false, start + Duration::from_millis(50))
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
        assert!(!detector.update(true, true, start));
        assert!(!detector.update(false, false, start + Duration::from_millis(50)));

        assert!(!detector.update(true, false, start + Duration::from_millis(100)));
        assert!(!detector.update(false, false, start + Duration::from_millis(500)));
    }
}
