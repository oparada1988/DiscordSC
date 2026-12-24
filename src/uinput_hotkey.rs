//! Lightweight Linux `/dev/uinput` key-chord injector (with `ydotool` / `xdotool` fallback)
//! so Official Discord actions restricted by Partner-only RPC (such as Screen Share) can
//! emit a real kernel keyboard shortcut that Discord can both record in Settings → Keybinds
//! and trigger while running on Wayland, X11, or Flatpak.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const SYN_REPORT: u16 = 0x00;

const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;

#[repr(C)]
struct InputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputUserDev {
    name: [u8; 80],
    id: InputId,
    ff_effects_max: u32,
    absmax: [i32; 64],
    absmin: [i32; 64],
    absfuzz: [i32; 64],
    absflat: [i32; 64],
}

struct PersistentUinput {
    file: std::fs::File,
}

impl Drop for PersistentUinput {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _);
        }
    }
}

static PERSISTENT_UINPUT: OnceLock<Mutex<Option<PersistentUinput>>> = OnceLock::new();

fn create_persistent_uinput_keyboard() -> Option<PersistentUinput> {
    let mut file = OpenOptions::new().write(true).open("/dev/uinput").ok()?;
    let fd = file.as_raw_fd();
    unsafe {
        if libc::ioctl(fd, UI_SET_EVBIT as _, EV_KEY as libc::c_int) < 0 {
            return None;
        }
        if libc::ioctl(fd, UI_SET_EVBIT as _, EV_SYN as libc::c_int) < 0 {
            return None;
        }
        // Enable standard keyboard keycodes (1..=248 covers modifiers, letters, numbers, F1-F24)
        for code in 1..=248 {
            let _ = libc::ioctl(fd, UI_SET_KEYBIT as _, code as libc::c_int);
        }
    }

    let mut uidev = UinputUserDev {
        name: [0u8; 80],
        id: InputId {
            bustype: 0x03, // BUS_USB
            vendor: 0x1234,
            product: 0x5679,
            version: 1,
        },
        ff_effects_max: 0,
        absmax: [0; 64],
        absmin: [0; 64],
        absfuzz: [0; 64],
        absflat: [0; 64],
    };
    let name = b"Ballista Discord Virtual Keyboard";
    uidev.name[..name.len()].copy_from_slice(name);

    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&uidev as *const UinputUserDev) as *const u8,
            std::mem::size_of::<UinputUserDev>(),
        )
    };
    file.write_all(bytes).ok()?;
    unsafe {
        if libc::ioctl(fd, UI_DEV_CREATE as _) < 0 {
            return None;
        }
    }
    // Give udev / compositor a brief moment to register the new virtual keyboard.
    thread::sleep(Duration::from_millis(120));
    Some(PersistentUinput { file })
}

fn write_event(file: &mut std::fs::File, type_: u16, code: u16, value: i32) -> std::io::Result<()> {
    let ev = InputEvent {
        tv_sec: 0,
        tv_usec: 0,
        type_,
        code,
        value,
    };
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&ev as *const InputEvent) as *const u8,
            std::mem::size_of::<InputEvent>(),
        )
    };
    file.write_all(bytes)
}

fn send_uinput_chord(codes: &[u16]) -> bool {
    let lock = PERSISTENT_UINPUT.get_or_init(|| Mutex::new(create_persistent_uinput_keyboard()));
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    if guard.is_none() {
        *guard = create_persistent_uinput_keyboard();
    }
    let Some(dev) = guard.as_mut() else {
        return false;
    };

    for &code in codes {
        if write_event(&mut dev.file, EV_KEY, code, 1).is_err() {
            *guard = None;
            return false;
        }
        let _ = write_event(&mut dev.file, EV_SYN, SYN_REPORT, 0);
        thread::sleep(Duration::from_millis(8));
    }
    thread::sleep(Duration::from_millis(35));
    for &code in codes.iter().rev() {
        let _ = write_event(&mut dev.file, EV_KEY, code, 0);
        let _ = write_event(&mut dev.file, EV_SYN, SYN_REPORT, 0);
        thread::sleep(Duration::from_millis(8));
    }
    true
}

/// Maps a single human-readable key token (e.g. `"Ctrl"`, `"Shift"`, `"F9"`, `"S"`)
/// to its Linux `input-event-codes.h` keycode.
pub fn token_to_keycode(token: &str) -> Option<u16> {
    match token.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "lctrl" | "ctrl_l" => Some(29),
        "rctrl" | "ctrl_r" => Some(97),
        "shift" | "lshift" | "shift_l" => Some(42),
        "rshift" | "shift_r" => Some(54),
        "alt" | "lalt" | "alt_l" => Some(56),
        "ralt" | "alt_r" | "altgr" => Some(100),
        "super" | "meta" | "win" | "cmd" | "lsuper" => Some(125),
        "esc" | "escape" => Some(1),
        "tab" => Some(15),
        "enter" | "return" => Some(28),
        "space" => Some(57),
        "backspace" => Some(14),
        "delete" | "del" => Some(111),
        "insert" | "ins" => Some(110),
        "home" => Some(102),
        "end" => Some(107),
        "pageup" | "pgup" => Some(104),
        "pagedown" | "pgdn" => Some(109),
        "up" => Some(103),
        "down" => Some(108),
        "left" => Some(105),
        "right" => Some(106),
        "0" => Some(11),
        "1" => Some(2),
        "2" => Some(3),
        "3" => Some(4),
        "4" => Some(5),
        "5" => Some(6),
        "6" => Some(7),
        "7" => Some(8),
        "8" => Some(9),
        "9" => Some(10),
        "a" => Some(30),
        "b" => Some(48),
        "c" => Some(46),
        "d" => Some(32),
        "e" => Some(18),
        "f" => Some(33),
        "g" => Some(34),
        "h" => Some(35),
        "i" => Some(23),
        "j" => Some(36),
        "k" => Some(37),
        "l" => Some(38),
        "m" => Some(50),
        "n" => Some(49),
        "o" => Some(24),
        "p" => Some(25),
        "q" => Some(16),
        "r" => Some(19),
        "s" => Some(31),
        "t" => Some(20),
        "u" => Some(22),
        "v" => Some(47),
        "w" => Some(17),
        "x" => Some(45),
        "y" => Some(21),
        "z" => Some(44),
        "f1" => Some(59),
        "f2" => Some(60),
        "f3" => Some(61),
        "f4" => Some(62),
        "f5" => Some(63),
        "f6" => Some(64),
        "f7" => Some(65),
        "f8" => Some(66),
        "f9" => Some(67),
        "f10" => Some(68),
        "f11" => Some(87),
        "f12" => Some(88),
        "f13" => Some(183),
        "f14" => Some(184),
        "f15" => Some(185),
        "f16" => Some(186),
        "f17" => Some(187),
        "f18" => Some(188),
        "f19" => Some(189),
        "f20" => Some(190),
        "f21" => Some(191),
        "f22" => Some(192),
        "f23" => Some(193),
        "f24" => Some(194),
        _ => None,
    }
}

/// Parses a hotkey combo string like `"Ctrl+Alt+Shift+F9"` into Linux keycodes.
pub fn parse_chord(combo: &str) -> Vec<u16> {
    combo
        .split('+')
        .filter_map(|part| token_to_keycode(part))
        .collect()
}

/// Fires a hotkey chord asynchronously via `/dev/uinput`, falling back to `ydotool` / `xdotool`.
pub fn fire_hotkey_async(combo: String) {
    let trimmed = combo.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    thread::spawn(move || {
        let codes = parse_chord(&trimmed);
        if !codes.is_empty() && send_uinput_chord(&codes) {
            return;
        }
        // Fallback 1: ydotool
        if !codes.is_empty() {
            let mut args: Vec<String> = vec!["key".into()];
            for &c in &codes {
                args.push(format!("{c}:1"));
            }
            for &c in codes.iter().rev() {
                args.push(format!("{c}:0"));
            }
            if let Ok(st) = Command::new("ydotool").args(&args).status() {
                if st.success() {
                    return;
                }
            }
        }
        // Fallback 2: xdotool
        let xdo = trimmed.replace("Ctrl", "ctrl").replace("Alt", "alt").replace("Shift", "shift");
        if let Ok(st) = Command::new("xdotool").args(["key", &xdo]).status() {
            if st.success() {
                return;
            }
        }
        eprintln!(
            "[ballista-discord] Hotkey '{trimmed}' could not inject input (/dev/uinput, ydotool, xdotool failed)"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_screenshare_chord() {
        assert_eq!(parse_chord("Ctrl+Alt+Shift+F9"), vec![29, 56, 42, 67]);
        assert_eq!(parse_chord("F20"), vec![190]);
        assert_eq!(parse_chord("ctrl + shift + s"), vec![29, 42, 31]);
    }
}
