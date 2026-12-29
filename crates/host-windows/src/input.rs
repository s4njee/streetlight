//! Keyboard and mouse through SendInput. From xv's Windows host.
use std::mem::size_of;
use std::sync::atomic::{AtomicU32, Ordering};

use streetlight_proto::control::{InputEvent, MouseButton};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

use crate::held::Held;
use streetlight_proto::control::DisplayInfo;

/// How many key presses, clicks and refusals by Windows there were, for the log. Never which keys.
#[derive(Debug)]
pub struct Counts { pub keys: u32, pub clicks: u32, pub refused: u32 }

static KEYS: AtomicU32 = AtomicU32::new(0);
static CLICKS: AtomicU32 = AtomicU32::new(0);
static REFUSED: AtomicU32 = AtomicU32::new(0);

pub fn counts() -> Counts {
    let read = |count: &AtomicU32| count.load(Ordering::Relaxed);
    Counts { keys: read(&KEYS), clicks: read(&CLICKS), refused: read(&REFUSED) }
}

/// Returns true when Windows rejected an attempted input injection.
pub(super) fn deliver(held: &mut Held, region: &DisplayInfo, event: InputEvent) -> bool {
    match event {
        InputEvent::Key { down: true, .. } => { KEYS.fetch_add(1, Ordering::Relaxed); }
        InputEvent::MouseButton { down: true, .. } => { CLICKS.fetch_add(1, Ordering::Relaxed); }
        _ => {}
    }
    match send(&event, Some(region)) {
        Some(true) => held.record(&event),
        Some(false) => { REFUSED.fetch_add(1, Ordering::Relaxed); return true }
        None => {}
    }
    false
}


pub(super) fn release(held: &mut Held) {
    for event in held.release_all() {
        if send(&event, None) == Some(false) {
            // A desktop or privilege change can reject the release. Keep it
            // pending for the next time the host can inject on the user desktop.
            match event {
                InputEvent::Key { code, .. } => held.record(&InputEvent::Key { code, down: true }),
                InputEvent::MouseButton { button, .. } => {
                    held.record(&InputEvent::MouseButton { button, down: true })
                }
                _ => {}
            }
        }
    }
}

fn send(event: &InputEvent, region: Option<&DisplayInfo>) -> Option<bool> {
    let input = match *event {
        InputEvent::Key { code, down } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: keyboard_input(code, down)?,
            },
        },
        InputEvent::MouseMove { dx, dy } => mouse(MOUSEEVENTF_MOVE, dx, dy, 0),
        InputEvent::MouseAbs { x, y } => {
            let region = region?;
            
            // SendInput expects coordinates over the entire virtual desktop,
            // even when the viewer is watching one secondary display.
            let (left, top, width, height) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            if width <= 0 || height <= 0 {
                return None;
            }
            mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                absolute(x, region.x, region.width as usize, left, width),
                absolute(y, region.y, region.height as usize, top, height),
                0,
            )
        }
        InputEvent::MouseButton { button, down } => {
            let (press, release, data) = match button {
                MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                MouseButton::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
                MouseButton::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
            };
            mouse(if down { press } else { release }, 0, 0, data)
        }
        InputEvent::Text(ref text) => {
            let events: Vec<INPUT> = text.chars().flat_map(character).collect();
            return (!events.is_empty()).then(|| inject(&events));
        }
        InputEvent::Scroll { dx, dy } => {
            let mut events = [INPUT::default(); 2];
            let mut n = 0;
            for (delta, kind) in [(dy, MOUSEEVENTF_WHEEL), (dx, MOUSEEVENTF_HWHEEL)] {
                if delta != 0 {
                    events[n] = mouse(kind, 0, 0, delta as u32);
                    n += 1;
                }
            }
            return (n > 0).then(|| inject(&events[..n]));
        }
        _ => return None,
    };
    Some(inject(&[input]))
}

fn keyboard_input(code: u16, down: bool) -> Option<KEYBDINPUT> {
    let release = if down {
        KEYBD_EVENT_FLAGS(0)
    } else {
        KEYEVENTF_KEYUP
    };
    // Set 1 encodes Pause with an E1 sequence. SendInput's extended flag only encodes E0.
    if code == KEY_PAUSE {
        return Some(KEYBDINPUT {
            wVk: VK_PAUSE,
            dwFlags: release,
            ..Default::default()
        });
    }
    let scan = scancode(code)?;
    let extended = if scan & 0xff00 == 0xe000 {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    Some(KEYBDINPUT {
        wScan: scan & 0xff,
        dwFlags: KEYEVENTF_SCANCODE | release | extended,
        ..Default::default()
    })
}

/// A character whatever the keyboard layout, pressed and released.
fn character(character: char) -> Vec<INPUT> {
    let key = |ki| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    };
    let named = match character {
        '\n' => Some(VK_RETURN),
        '\t' => Some(VK_TAB),
        '\u{8}' => Some(VK_BACK),
        _ => None,
    };
    let mut events = Vec::new();
    let mut units = [0; 2];
    for &unit in character.encode_utf16(&mut units).iter() {
        for release in [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP] {
            events.push(key(match named {
                Some(code) => KEYBDINPUT {
                    wVk: code,
                    dwFlags: release,
                    ..Default::default()
                },
                None => KEYBDINPUT {
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | release,
                    ..Default::default()
                },
            }));
        }
    }
    events
}

fn absolute(value: u16, origin: i32, span: usize, virtual_origin: i32, virtual_span: i32) -> i32 {
    let pixel = i64::from(origin) - i64::from(virtual_origin)
        + (i64::from(value) * (span.saturating_sub(1) as i64) + 32767) / 65535;
    let span = i64::from(virtual_span);
    // Use the center of the selected pixel in Win32's 16-bit coordinate grid.
    ((pixel * 65536 + 32768) / span).clamp(0, 65535) as i32
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn inject(events: &[INPUT]) -> bool {
    // SendInput checks the interactive desktop and Windows integrity level.
    unsafe { SendInput(events, size_of::<INPUT>() as i32) as usize == events.len() }
}

#[cfg(test)]
#[test]
fn movement_and_extended_keys_build_scan_code_press_and_release_records() {
    for (evdev, scan, flags) in [
        (17, 0x11, KEYEVENTF_SCANCODE), // W position (Z on French AZERTY)
        (30, 0x1e, KEYEVENTF_SCANCODE), // A position (Q on French AZERTY)
        (31, 0x1f, KEYEVENTF_SCANCODE), // S
        (32, 0x20, KEYEVENTF_SCANCODE), // D
        (103, 0x48, KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY), // Up
        (72, 0x48, KEYEVENTF_SCANCODE), // Numpad 8
        (97, 0x1d, KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY), // Right Ctrl
    ] {
        let press = keyboard_input(evdev, true).unwrap();
        let release = keyboard_input(evdev, false).unwrap();
        assert_eq!((press.wVk.0, press.wScan, press.dwFlags), (0, scan, flags));
        assert_eq!(
            (release.wVk.0, release.wScan, release.dwFlags),
            (0, scan, flags | KEYEVENTF_KEYUP)
        );
    }
    let pause = keyboard_input(KEY_PAUSE, false).unwrap();
    assert_eq!((pause.wVk, pause.dwFlags), (VK_PAUSE, KEYEVENTF_KEYUP));
    assert!(keyboard_input(0, true).is_none());
}

const KEY_PAUSE: u16 = 119;

/// Windows Scan Code Set 1. The high byte is 0xE0 for extended keys.
/// Pause has an E1 sequence and is handled by the Windows injector.
fn scancode(key: u16) -> Option<u16> {
    Some(match key {
        1..=83 | 86..=88 => key,
        89 => 0x73,                    // International Ro
        92 => 0x79,                    // Convert
        94 => 0x7b,                    // NonConvert
        96 => 0xe01c,                  // Numpad Enter
        97 => 0xe01d,                  // Right Ctrl
        98 => 0xe035,                  // Numpad Divide
        99 => 0xe037,                  // Print Screen
        100 => 0xe038,                 // Right Alt
        102 => 0xe047,                 // Home
        103 => 0xe048,                 // Up
        104 => 0xe049,                 // Page Up
        105 => 0xe04b,                 // Left
        106 => 0xe04d,                 // Right
        107 => 0xe04f,                 // End
        108 => 0xe050,                 // Down
        109 => 0xe051,                 // Page Down
        110 => 0xe052,                 // Insert
        111 => 0xe053,                 // Delete
        113 => 0xe020,                 // Mute
        114 => 0xe02e,                 // Volume down
        115 => 0xe030,                 // Volume up
        117 => 0x59,                   // Numpad Equals
        125 => 0xe05b,                 // Left Windows
        126 => 0xe05c,                 // Right Windows
        127 => 0xe05d,                 // Context menu
        158 => 0xe06a,                 // Browser back
        159 => 0xe069,                 // Browser forward
        163 => 0xe019,                 // Media next
        164 => 0xe022,                 // Media play/pause
        165 => 0xe010,                 // Media previous
        166 => 0xe024,                 // Media stop
        183..=193 => key - 183 + 0x64, // F13–F23
        194 => 0x76,                   // F24
        _ => return None,
    })
}
