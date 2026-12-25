import Carbon
import Foundation

// Uttr records physical keys, so match virtual key codes independently of the input language.
private let keyCodes: [String: Int] = [
    "a": kVK_ANSI_A, "b": kVK_ANSI_B, "c": kVK_ANSI_C, "d": kVK_ANSI_D,
    "e": kVK_ANSI_E, "f": kVK_ANSI_F, "g": kVK_ANSI_G, "h": kVK_ANSI_H,
    "i": kVK_ANSI_I, "j": kVK_ANSI_J, "k": kVK_ANSI_K, "l": kVK_ANSI_L,
    "m": kVK_ANSI_M, "n": kVK_ANSI_N, "o": kVK_ANSI_O, "p": kVK_ANSI_P,
    "q": kVK_ANSI_Q, "r": kVK_ANSI_R, "s": kVK_ANSI_S, "t": kVK_ANSI_T,
    "u": kVK_ANSI_U, "v": kVK_ANSI_V, "w": kVK_ANSI_W, "x": kVK_ANSI_X,
    "y": kVK_ANSI_Y, "z": kVK_ANSI_Z,
    "0": kVK_ANSI_0, "1": kVK_ANSI_1, "2": kVK_ANSI_2, "3": kVK_ANSI_3,
    "4": kVK_ANSI_4, "5": kVK_ANSI_5, "6": kVK_ANSI_6, "7": kVK_ANSI_7,
    "8": kVK_ANSI_8, "9": kVK_ANSI_9,
    "-": kVK_ANSI_Minus, "=": kVK_ANSI_Equal, "[": kVK_ANSI_LeftBracket,
    "]": kVK_ANSI_RightBracket, "\\": kVK_ANSI_Backslash, ";": kVK_ANSI_Semicolon,
    "'": kVK_ANSI_Quote, ",": kVK_ANSI_Comma, ".": kVK_ANSI_Period,
    "/": kVK_ANSI_Slash, "`": kVK_ANSI_Grave, "§": kVK_ISO_Section,
    "space": kVK_Space, "tab": kVK_Tab, "return": kVK_Return, "escape": kVK_Escape,
    "delete": kVK_Delete, "forwarddelete": kVK_ForwardDelete, "home": kVK_Home,
    "end": kVK_End, "pageup": kVK_PageUp, "pagedown": kVK_PageDown,
    "left": kVK_LeftArrow, "right": kVK_RightArrow, "up": kVK_UpArrow, "down": kVK_DownArrow,
    "f1": kVK_F1, "f2": kVK_F2, "f3": kVK_F3, "f4": kVK_F4, "f5": kVK_F5,
    "f6": kVK_F6, "f7": kVK_F7, "f8": kVK_F8, "f9": kVK_F9, "f10": kVK_F10,
    "f11": kVK_F11, "f12": kVK_F12, "f13": kVK_F13, "f14": kVK_F14, "f15": kVK_F15,
    "f16": kVK_F16, "f17": kVK_F17, "f18": kVK_F18, "f19": kVK_F19, "f20": kVK_F20,
    "keypad0": kVK_ANSI_Keypad0, "keypad1": kVK_ANSI_Keypad1, "keypad2": kVK_ANSI_Keypad2,
    "keypad3": kVK_ANSI_Keypad3, "keypad4": kVK_ANSI_Keypad4, "keypad5": kVK_ANSI_Keypad5,
    "keypad6": kVK_ANSI_Keypad6, "keypad7": kVK_ANSI_Keypad7, "keypad8": kVK_ANSI_Keypad8,
    "keypad9": kVK_ANSI_Keypad9, "keypadenter": kVK_ANSI_KeypadEnter,
    "keypaddecimal": kVK_ANSI_KeypadDecimal, "keypadmultiply": kVK_ANSI_KeypadMultiply,
    "keypadplus": kVK_ANSI_KeypadPlus, "keypadminus": kVK_ANSI_KeypadMinus,
    "keypaddivide": kVK_ANSI_KeypadDivide, "keypadequals": kVK_ANSI_KeypadEquals,
    "keypadclear": kVK_ANSI_KeypadClear, "keypadcomma": kVK_JIS_KeypadComma,
    "¥": kVK_JIS_Yen, "jisunderscore": kVK_JIS_Underscore, "kana": kVK_JIS_Kana, "eisu": kVK_JIS_Eisu,
]

func matchesSystemShortcut(_ shortcut: String, _ entries: [[String: Any]]) -> Bool {
    let parts = shortcut.components(separatedBy: "+")
    guard let key = parts.last, let code = keyCodes[key] else { return false }
    var modifiers = 0
    for part in parts.dropLast() {
        switch part {
        case "command": modifiers |= cmdKey
        case "ctrl": modifiers |= controlKey
        case "option": modifiers |= optionKey
        case "shift": modifiers |= shiftKey
        case "fn": modifiers |= kEventKeyModifierFnMask
        default: return false
        }
    }
    // Carbon includes the secondary Fn bit for function and navigation keys.
    let implicitFn = (key.first == "f" && Int(key.dropFirst()) != nil)
        || ["left", "right", "up", "down", "home", "end", "pageup", "pagedown", "forwarddelete"].contains(key)
    return entries.contains { entry in
        guard entry[kHISymbolicHotKeyEnabled] as? Bool == true,
              entry[kHISymbolicHotKeyCode] as? Int == code,
              let flags = entry[kHISymbolicHotKeyModifiers] as? Int else { return false }
        return flags == modifiers || (implicitFn && flags == (modifiers | kEventKeyModifierFnMask))
    }
}

@_cdecl("uttr_system_shortcut_in_use")
public func systemShortcutInUse(_ shortcut: UnsafePointer<CChar>) -> Bool {
    // CopySymbolicHotKeys is not thread safe. Read only on save, never on key events.
    let value = String(cString: shortcut)
    func check() -> Bool {
        var keys: Unmanaged<CFArray>?
        guard CopySymbolicHotKeys(&keys) == noErr,
              let entries = keys?.takeRetainedValue() as? [[String: Any]] else { return false }
        return matchesSystemShortcut(value, entries)
    }
    return Thread.isMainThread ? check() : DispatchQueue.main.sync(execute: check)
}
