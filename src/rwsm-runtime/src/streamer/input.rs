//! Windows' keys, clicks and scrolling as input for macOS, through the engine's USB keyboard and tablet.
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button { Left, Right, Middle }

impl Button {
    pub const ALL: [Button; 3] = [Button::Left, Button::Right, Button::Middle];
    fn name(self) -> &'static str { match self { Button::Left => "left", Button::Right => "right", Button::Middle => "middle" } }
    pub fn bit(self) -> u8 { 1 << self as u8 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// The pointer; the whole screen is 32767 wide and high.
    Move(i32, i32),
    Button(Button, bool),
    /// One notch of the wheel, up (true) or down.
    Notch(bool),
    /// A key by the engine's name for it.
    Key(&'static str, bool),
}
use Event::*;

/// What goes to the engine at once: it tells macOS the devices' state once per command, so a press and its
/// release in one can come to nothing.
#[derive(Debug, PartialEq)]
pub struct Batch { at: Option<(i32, i32)>, pub event: Option<Event> }

/// Only the pointer's last place before each event counts. Every notch is a report of its own: macOS
/// scrolls a report with several as if it were about one pixel (Finder on macOS 27: 3 notches in one
/// report 1 px, in three 41 px).
pub fn batches(events: &[Event]) -> Vec<Batch> {
    let (mut out, mut at, mut rest) = (Vec::new(), None, events);
    while let [event, after @ ..] = rest {
        rest = after;
        match *event {
            Move(x, y) => at = Some((x, y)),
            // Between two sideways notches (Streamer::scroll) Shift stays down.
            Key("shift", false) if after.first() == Some(&Key("shift", true)) => rest = &after[1..],
            event => out.push(Batch { at: at.take(), event: Some(event) }),
        }
    }
    if at.is_some() { out.push(Batch { at, event: None }); }
    out
}

impl Batch {
    pub fn command(&self) -> String {
        let mut events = Vec::new();
        if let Some((x, y)) = self.at {
            for (axis, value) in [("x", x), ("y", y)] { events.push(format!(r#"{{"type":"abs","data":{{"axis":"{axis}","value":{value}}}}}"#)); }
        }
        let button = |name: &str, down: bool| format!(r#"{{"type":"btn","data":{{"down":{down},"button":"{name}"}}}}"#);
        match self.event {
            Some(Button(b, down)) => events.push(button(b.name(), down)),
            Some(Notch(up)) => events.extend([true, false].map(|down| button(if up { "wheel-up" } else { "wheel-down" }, down))),
            Some(Key(key, down)) => events.push(format!(r#"{{"type":"key","data":{{"down":{down},"key":{{"type":"qcode","data":"{key}"}}}}}}"#)),
            Some(Move(..)) | None => {}
        }
        format!(r#"{{"execute":"input-send-event","arguments":{{"events":[{}]}}}}"#, events.join(","))
    }
}

/// Spaces out only bursts that would overrun the USB devices' queues; typing by hand never waits.
#[derive(Default)]
pub struct Cadence { keyboard_due: u64, pointer_due: u64, wheel_due: u64 }

impl Cadence {
    /// macOS asks both devices every 1 ms (RWSM's the engine): this keeps each change in a report of its own.
    fn interval(event: Event) -> u64 {
        match event {
            // These take two entries in the engine's queue.
            Key("ctrl_r" | "alt_r" | "meta_l" | "meta_r" | "insert" | "delete" | "home" | "end" | "pgup" | "pgdn"
                | "left" | "right" | "up" | "down" | "kp_divide", _) => 3,
            Key(..) => 2,
            Button(..) => 3,
            Notch(_) => 4,
            Move(..) => 0,
        }
    }

    /// Milliseconds to wait before sending this.
    pub fn wait(&self, batch: &Batch, now: u64) -> u64 {
        let due = match batch.event {
            // Sideways scrolling is Shift + wheel, on two devices: the wheel waits for the keyboard's
            // report (Shift down), and the next key for the wheel's (Shift up after it).
            Some(Key(..)) => self.keyboard_due.max(self.wheel_due),
            Some(Notch(_)) => self.pointer_due.max(self.keyboard_due),
            Some(_) => self.pointer_due,
            None => 0,
        };
        due.saturating_sub(now)
    }

    pub fn sent(&mut self, batch: &Batch, now: u64) {
        let Some(event) = batch.event else { return };
        let due = now + Self::interval(event);
        if matches!(event, Key(..)) { self.keyboard_due = due; } else { self.pointer_due = due; }
        if matches!(event, Notch(_)) { self.wheel_due = due; }
    }
}

/// The engine's name for a Windows key.
pub fn qcode(vk: u32) -> Option<&'static str> {
    const LETTERS: [&str; 26] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z"];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    const KEYPAD: [&str; 10] = ["kp_0", "kp_1", "kp_2", "kp_3", "kp_4", "kp_5", "kp_6", "kp_7", "kp_8", "kp_9"];
    const FUNCTION: [&str; 12] = ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12"];
    let vk = vk as u16;
    // Which character these keys type depends on the Windows layout (Turkish Q: the key right of M is
    // VK_OEM_2), and macOS wants the key itself: that is its scan code.
    if matches!(vk, VK_OEM_1 | VK_OEM_PLUS..=VK_OEM_3 | VK_OEM_4..=VK_OEM_8 | VK_OEM_102) {
        let key = match unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } {
            0x0c => "minus",
            0x0d => "equal",
            0x1a => "bracket_left",
            0x1b => "bracket_right",
            0x27 => "semicolon",
            0x28 => "apostrophe",
            0x29 => "grave_accent",
            0x2b => "backslash",
            0x33 => "comma",
            0x34 => "dot",
            0x35 => "slash",
            0x56 => "less",
            _ => "",
        };
        if !key.is_empty() { return Some(key); }
    }
    Some(match vk {
        VK_A..=VK_Z => LETTERS[(vk - VK_A) as usize],
        VK_0..=VK_9 => DIGITS[(vk - VK_0) as usize],
        VK_NUMPAD0..=VK_NUMPAD9 => KEYPAD[(vk - VK_NUMPAD0) as usize],
        VK_F1..=VK_F12 => FUNCTION[(vk - VK_F1) as usize],
        VK_RETURN => "ret",
        VK_TAB => "tab",
        VK_SPACE => "spc",
        VK_BACK => "backspace",
        VK_ESCAPE => "esc",
        VK_DELETE => "delete",
        VK_INSERT => "insert",
        VK_HOME => "home",
        VK_END => "end",
        VK_PRIOR => "pgup",
        VK_NEXT => "pgdn",
        VK_LEFT => "left",
        VK_RIGHT => "right",
        VK_UP => "up",
        VK_DOWN => "down",
        VK_CAPITAL => "caps_lock",
        // Ctrl is Command and the Windows key Control: the usual shortcuts (Ctrl+C, Ctrl+S, Ctrl+Z...)
        // do what a Windows user expects.
        VK_CONTROL | VK_LCONTROL => "meta_l",
        VK_RCONTROL => "meta_r",
        VK_LWIN => "ctrl",
        VK_RWIN => "ctrl_r",
        VK_SHIFT | VK_LSHIFT => "shift",
        VK_RSHIFT => "shift_r",
        VK_MENU | VK_LMENU => "alt",
        VK_RMENU => "alt_r",
        VK_OEM_1 => "semicolon",
        VK_OEM_PLUS => "equal",
        VK_OEM_COMMA => "comma",
        VK_OEM_MINUS => "minus",
        VK_OEM_PERIOD => "dot",
        VK_OEM_2 => "slash",
        VK_OEM_3 => "grave_accent",
        VK_OEM_4 => "bracket_left",
        VK_OEM_5 => "backslash",
        VK_OEM_6 => "bracket_right",
        VK_OEM_7 => "apostrophe",
        VK_OEM_102 => "less",
        VK_MULTIPLY => "kp_multiply",
        VK_ADD => "kp_add",
        VK_SUBTRACT => "kp_subtract",
        VK_DECIMAL => "kp_decimal",
        VK_DIVIDE => "kp_divide",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(events: &[Event]) -> Vec<(Option<(i32, i32)>, Option<Event>)> { batches(events).into_iter().map(|b| (b.at, b.event)).collect() }

    #[test]
    fn splits_events_for_the_devices() {
        use super::Button::{Left, Right};
        let clicks = sent(&[Move(1, 1), Move(2, 2), Button(Left, true), Button(Left, false), Button(Right, true), Button(Right, false)]);
        assert_eq!(clicks, [(Some((2, 2)), Some(Button(Left, true))), (None, Some(Button(Left, false))), (None, Some(Button(Right, true))), (None, Some(Button(Right, false)))]);
        assert_eq!(sent(&[Move(1, 1), Move(2, 2)]), [(Some((2, 2)), None)]);
        assert_eq!(sent(&[Notch(true); 20]).len(), 20);
        let sideways = [Key("shift", true), Notch(false), Key("shift", false)].repeat(2);
        assert_eq!(sent(&sideways).iter().map(|b| b.1.unwrap()).collect::<Vec<_>>(), [Key("shift", true), Notch(false), Notch(false), Key("shift", false)]);
        assert_eq!(batches(&[Move(1, 2), Notch(true)])[0].command(), concat!(r#"{"execute":"input-send-event","arguments":{"events":["#,
            r#"{"type":"abs","data":{"axis":"x","value":1}},{"type":"abs","data":{"axis":"y","value":2}},"#,
            r#"{"type":"btn","data":{"down":true,"button":"wheel-up"}},{"type":"btn","data":{"down":false,"button":"wheel-up"}}]}}"#));
        assert!(batches(&[Key("a", true)])[0].command().contains(r#"{"type":"key","data":{"down":true,"key":{"type":"qcode","data":"a"}}}"#));
    }

    #[test]
    fn paces_only_bursts() {
        let one = |event| Batch { at: None, event: Some(event) };
        let (a, click, notch, moved) = (one(Key("a", true)), one(Button(super::Button::Left, true)), one(Notch(true)), Batch { at: Some((1, 1)), event: None });
        let mut c = Cadence::default();
        assert_eq!(c.wait(&a, 100), 0);
        c.sent(&a, 100);
        assert_eq!([101, 102, 300].map(|now| c.wait(&a, now)), [1, 0, 0]);
        assert_eq!((c.wait(&moved, 101), c.wait(&click, 101)), (0, 0));   // the pointer doesn't wait for the keyboard
        c.sent(&click, 200);
        assert_eq!(c.wait(&click, 201), 2);
        // Shift + wheel, in order across both devices.
        let shift = one(Key("shift", true));
        c.sent(&shift, 500);
        assert_eq!(c.wait(&notch, 500), 2);
        c.sent(&notch, 502);
        assert_eq!((c.wait(&notch, 502), c.wait(&shift, 502)), (4, 4));
    }

    #[test]
    fn names_keys() {
        assert_eq!([VK_A, VK_9, VK_F12, VK_NUMPAD3, VK_LCONTROL, VK_LWIN].map(|vk| qcode(vk as u32)), ["a", "9", "f12", "kp_3", "meta_l", "ctrl"].map(Some));
        assert_eq!(qcode(VK_VOLUME_UP as u32), None);
    }
}
