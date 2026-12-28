import AppKit
import Carbon.HIToolbox
import Foundation

/// Parsed macOS virtual key code and Carbon modifier mask for a global hotkey.
struct HotKeyChord: Equatable, Sendable {
	let keyCode: UInt32
	let modifiers: UInt32

	/// Parses human-readable chords such as `"Alt+Space"`, `"Cmd+Shift+K"`, or `"Ctrl+Space"`.
	static func parse(_ spec: String) -> HotKeyChord? {
		let parts =
			spec
			.split(separator: "+")
			.map { $0.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
			.filter { !$0.isEmpty }
		guard let keyPart = parts.last else { return nil }

		var modifiers: UInt32 = 0
		for token in parts.dropLast() {
			switch token {
			case "cmd", "command", "super", "meta":
				modifiers |= UInt32(cmdKey)
			case "alt", "opt", "option":
				modifiers |= UInt32(optionKey)
			case "ctrl", "control":
				modifiers |= UInt32(controlKey)
			case "shift":
				modifiers |= UInt32(shiftKey)
			default:
				return nil
			}
		}

		guard let keyCode = virtualKeyCode(for: keyPart) else { return nil }
		return HotKeyChord(keyCode: keyCode, modifiers: modifiers)
	}

	/// Formats an `NSEvent` key press into a canonical chord spec (for example `"Alt+Space"`).
	///
	/// Requires at least one modifier key so bare typing keys cannot be bound globally.
	@MainActor
	static func spec(from event: NSEvent) -> String? {
		let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
		var parts: [String] = []
		if flags.contains(.control) { parts.append("Ctrl") }
		if flags.contains(.option) { parts.append("Alt") }
		if flags.contains(.shift) { parts.append("Shift") }
		if flags.contains(.command) { parts.append("Cmd") }
		guard !parts.isEmpty, let keyName = keyName(for: UInt32(event.keyCode)) else {
			return nil
		}
		parts.append(keyName)
		return parts.joined(separator: "+")
	}

	/// Formats a chord spec such as `"Alt+Space"` using macOS modifier glyphs (`"⌥ Space"`).
	static func displayString(for spec: String) -> String {
		let parts =
			spec
			.split(separator: "+")
			.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
			.filter { !$0.isEmpty }
		guard !parts.isEmpty else { return spec }

		let mapped = parts.map { token -> String in
			switch token.lowercased() {
			case "cmd", "command", "super", "meta": return "⌘"
			case "alt", "opt", "option": return "⌥"
			case "ctrl", "control": return "⌃"
			case "shift": return "⇧"
			case "space": return "Space"
			case "return", "enter": return "↩"
			case "tab": return "⇥"
			case "escape", "esc": return "⎋"
			default: return token.uppercased()
			}
		}
		return mapped.joined(separator: " ")
	}

	/// AppKit `NSMenuItem.keyEquivalent` string for this chord's key.
	///
	/// Letters stay lowercase so AppKit does not implicitly add Shift unless
	/// `.shift` is present in `modifierFlags`.
	var menuKeyEquivalent: String {
		Self.menuKeyEquivalent(for: keyCode) ?? ""
	}

	/// AppKit `NSMenuItem.keyEquivalentModifierMask` corresponding to Carbon `modifiers`.
	var modifierFlags: NSEvent.ModifierFlags {
		var flags: NSEvent.ModifierFlags = []
		if (modifiers & UInt32(cmdKey)) != 0 { flags.insert(.command) }
		if (modifiers & UInt32(optionKey)) != 0 { flags.insert(.option) }
		if (modifiers & UInt32(controlKey)) != 0 { flags.insert(.control) }
		if (modifiers & UInt32(shiftKey)) != 0 { flags.insert(.shift) }
		return flags
	}

	private static func menuKeyEquivalent(for keyCode: UInt32) -> String? {
		switch Int(keyCode) {
		case kVK_Space: return " "
		case kVK_Return: return "\r"
		case kVK_Tab: return "\t"
		case kVK_Escape: return "\u{1b}"
		default: return keyName(for: keyCode)?.lowercased()
		}
	}

	private static func keyName(for keyCode: UInt32) -> String? {
		switch Int(keyCode) {
		case kVK_Space: return "Space"
		case kVK_Return: return "Return"
		case kVK_Tab: return "Tab"
		case kVK_ANSI_A: return "A"
		case kVK_ANSI_B: return "B"
		case kVK_ANSI_C: return "C"
		case kVK_ANSI_D: return "D"
		case kVK_ANSI_E: return "E"
		case kVK_ANSI_F: return "F"
		case kVK_ANSI_G: return "G"
		case kVK_ANSI_H: return "H"
		case kVK_ANSI_I: return "I"
		case kVK_ANSI_J: return "J"
		case kVK_ANSI_K: return "K"
		case kVK_ANSI_L: return "L"
		case kVK_ANSI_M: return "M"
		case kVK_ANSI_N: return "N"
		case kVK_ANSI_O: return "O"
		case kVK_ANSI_P: return "P"
		case kVK_ANSI_Q: return "Q"
		case kVK_ANSI_R: return "R"
		case kVK_ANSI_S: return "S"
		case kVK_ANSI_T: return "T"
		case kVK_ANSI_U: return "U"
		case kVK_ANSI_V: return "V"
		case kVK_ANSI_W: return "W"
		case kVK_ANSI_X: return "X"
		case kVK_ANSI_Y: return "Y"
		case kVK_ANSI_Z: return "Z"
		case kVK_ANSI_0: return "0"
		case kVK_ANSI_1: return "1"
		case kVK_ANSI_2: return "2"
		case kVK_ANSI_3: return "3"
		case kVK_ANSI_4: return "4"
		case kVK_ANSI_5: return "5"
		case kVK_ANSI_6: return "6"
		case kVK_ANSI_7: return "7"
		case kVK_ANSI_8: return "8"
		case kVK_ANSI_9: return "9"
		case kVK_ANSI_Slash: return "/"
		case kVK_ANSI_Period: return "."
		case kVK_ANSI_Comma: return ","
		case kVK_ANSI_Semicolon: return ";"
		default: return nil
		}
	}

	private static func virtualKeyCode(for key: String) -> UInt32? {
		switch key {
		case "space": return UInt32(kVK_Space)
		case "return", "enter": return UInt32(kVK_Return)
		case "tab": return UInt32(kVK_Tab)
		case "escape", "esc": return UInt32(kVK_Escape)
		case "a": return UInt32(kVK_ANSI_A)
		case "b": return UInt32(kVK_ANSI_B)
		case "c": return UInt32(kVK_ANSI_C)
		case "d": return UInt32(kVK_ANSI_D)
		case "e": return UInt32(kVK_ANSI_E)
		case "f": return UInt32(kVK_ANSI_F)
		case "g": return UInt32(kVK_ANSI_G)
		case "h": return UInt32(kVK_ANSI_H)
		case "i": return UInt32(kVK_ANSI_I)
		case "j": return UInt32(kVK_ANSI_J)
		case "k": return UInt32(kVK_ANSI_K)
		case "l": return UInt32(kVK_ANSI_L)
		case "m": return UInt32(kVK_ANSI_M)
		case "n": return UInt32(kVK_ANSI_N)
		case "o": return UInt32(kVK_ANSI_O)
		case "p": return UInt32(kVK_ANSI_P)
		case "q": return UInt32(kVK_ANSI_Q)
		case "r": return UInt32(kVK_ANSI_R)
		case "s": return UInt32(kVK_ANSI_S)
		case "t": return UInt32(kVK_ANSI_T)
		case "u": return UInt32(kVK_ANSI_U)
		case "v": return UInt32(kVK_ANSI_V)
		case "w": return UInt32(kVK_ANSI_W)
		case "x": return UInt32(kVK_ANSI_X)
		case "y": return UInt32(kVK_ANSI_Y)
		case "z": return UInt32(kVK_ANSI_Z)
		case "0": return UInt32(kVK_ANSI_0)
		case "1": return UInt32(kVK_ANSI_1)
		case "2": return UInt32(kVK_ANSI_2)
		case "3": return UInt32(kVK_ANSI_3)
		case "4": return UInt32(kVK_ANSI_4)
		case "5": return UInt32(kVK_ANSI_5)
		case "6": return UInt32(kVK_ANSI_6)
		case "7": return UInt32(kVK_ANSI_7)
		case "8": return UInt32(kVK_ANSI_8)
		case "9": return UInt32(kVK_ANSI_9)
		case "/": return UInt32(kVK_ANSI_Slash)
		case ".": return UInt32(kVK_ANSI_Period)
		case ",": return UInt32(kVK_ANSI_Comma)
		case ";": return UInt32(kVK_ANSI_Semicolon)
		default: return nil
		}
	}
}

/// Registers a single system-wide hotkey via Carbon `RegisterEventHotKey`.
///
/// Carbon hotkeys fire reliably over fullscreen Spaces and do not require
/// macOS Accessibility or Input Monitoring permissions.
@MainActor
final class HotKeyManager {
	private static let hotKeySignature: OSType = 0x4153_484C  // "ASHL"
	private static let hotKeyID: UInt32 = 1

	private var eventHandler: EventHandlerRef?
	private var hotKeyRef: EventHotKeyRef?
	private let onTrigger: @MainActor () -> Void

	init(onTrigger: @escaping @MainActor () -> Void) {
		self.onTrigger = onTrigger
	}

	/// Registers or replaces the active global hotkey chord.
	@discardableResult
	func register(spec: String) -> Bool {
		guard let chord = HotKeyChord.parse(spec) else {
			return false
		}
		return register(chord: chord)
	}

	/// Registers or replaces the active global hotkey using a parsed chord.
	@discardableResult
	func register(chord: HotKeyChord) -> Bool {
		unregisterHotKey()
		installHandlerIfNeeded()

		let hotKeyID = EventHotKeyID(signature: Self.hotKeySignature, id: Self.hotKeyID)
		var ref: EventHotKeyRef?
		let status = RegisterEventHotKey(
			chord.keyCode,
			chord.modifiers,
			hotKeyID,
			GetApplicationEventTarget(),
			0,
			&ref
		)
		guard status == noErr, let ref else {
			return false
		}
		self.hotKeyRef = ref
		return true
	}

	/// Unregisters the current hotkey and removes the Carbon event handler.
	func unregister() {
		unregisterHotKey()
		if let handler = eventHandler {
			RemoveEventHandler(handler)
			eventHandler = nil
		}
	}

	private func unregisterHotKey() {
		if let ref = hotKeyRef {
			UnregisterEventHotKey(ref)
			hotKeyRef = nil
		}
	}

	private func installHandlerIfNeeded() {
		guard eventHandler == nil else { return }

		var eventSpec = EventTypeSpec(
			eventClass: OSType(kEventClassKeyboard),
			eventKind: UInt32(kEventHotKeyPressed)
		)
		let userData = Unmanaged.passUnretained(self).toOpaque()
		var handler: EventHandlerRef?
		let status = InstallEventHandler(
			GetApplicationEventTarget(),
			{ _, event, userData in
				guard let event, let userData else { return noErr }
				var triggeredID = EventHotKeyID()
				let err = GetEventParameter(
					event,
					EventParamName(kEventParamDirectObject),
					EventParamType(typeEventHotKeyID),
					nil,
					MemoryLayout<EventHotKeyID>.size,
					nil,
					&triggeredID
				)
				guard err == noErr,
					triggeredID.signature == HotKeyManager.hotKeySignature,
					triggeredID.id == HotKeyManager.hotKeyID
				else {
					return OSStatus(eventNotHandledErr)
				}

				let manager = Unmanaged<HotKeyManager>.fromOpaque(userData).takeUnretainedValue()
				MainActor.assumeIsolated {
					manager.onTrigger()
				}
				return noErr
			},
			1,
			&eventSpec,
			userData,
			&handler
		)
		if status == noErr {
			self.eventHandler = handler
		}
	}
}
