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
