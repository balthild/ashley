import ApplicationServices
import Carbon
import Foundation
import os

/// Shared state accessed from both the `CGEventTap` callback and `@MainActor`.
///
/// The tap callback runs on the main runloop, but updates `sessionActive`
/// synchronously before queuing `@MainActor` handlers so ultra-fast blind
/// `Cmd+Tab` press-and-release pairs stay strictly FIFO without dropping
/// the Command-release confirmation.
private final class TapSharedState: @unchecked Sendable {
	private static let relevantModifiers: CGEventFlags = [
		.maskCommand,
		.maskShift,
		.maskAlternate,
		.maskControl,
	]

	private let lock = OSAllocatedUnfairLock(initialState: false)
	var tap: CFMachPort?

	let onStep: @MainActor (Int32) -> Void
	let onConfirm: @MainActor () -> Void
	let onCancel: @MainActor () -> Void

	init(
		onStep: @escaping @MainActor (Int32) -> Void,
		onConfirm: @escaping @MainActor () -> Void,
		onCancel: @escaping @MainActor () -> Void
	) {
		self.onStep = onStep
		self.onConfirm = onConfirm
		self.onCancel = onCancel
	}

	var isSessionActive: Bool {
		lock.withLock { $0 }
	}

	func setSessionActive(_ active: Bool) {
		lock.withLock { $0 = active }
	}

	func handleEvent(type: CGEventType, event: CGEvent) -> Unmanaged<CGEvent>? {
		if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
			if let tap {
				CGEvent.tapEnable(tap: tap, enable: true)
			}
			return Unmanaged.passUnretained(event)
		}

		let flags = event.flags
		let mods = flags.intersection(Self.relevantModifiers)

		if type == .flagsChanged {
			if isSessionActive && !flags.contains(.maskCommand) {
				setSessionActive(false)
				DispatchQueue.main.async { [onConfirm] in
					MainActor.assumeIsolated {
						onConfirm()
					}
				}
			}
			// Never consume `flagsChanged` so OS modifier state stays consistent.
			return Unmanaged.passUnretained(event)
		}

		let keyCode = Int(event.getIntegerValueField(.keyboardEventKeycode))

		if type == .keyUp {
			if isSessionActive,
				keyCode == kVK_Tab || keyCode == kVK_Escape || keyCode == kVK_Return
					|| keyCode == kVK_ANSI_KeypadEnter
					|| keyCode == kVK_UpArrow || keyCode == kVK_DownArrow
					|| keyCode == kVK_LeftArrow || keyCode == kVK_RightArrow
			{
				return nil
			}
			return Unmanaged.passUnretained(event)
		}

		guard type == .keyDown else {
			return Unmanaged.passUnretained(event)
		}

		// Intercept strictly `Cmd+Tab` and `Cmd+Shift+Tab`, leaving chords like
		// `Cmd+Option+Tab`, `Cmd+Control+Tab`, and `Cmd+Backtick` untouched.
		if keyCode == kVK_Tab {
			let delta: Int32? =
				if mods == [.maskCommand] {
					1
				} else if mods == [.maskCommand, .maskShift] {
					-1
				} else {
					nil
				}
			if let delta {
				setSessionActive(true)
				DispatchQueue.main.async { [onStep] in
					MainActor.assumeIsolated {
						onStep(delta)
					}
				}
				return nil
			}
			return Unmanaged.passUnretained(event)
		}

		guard isSessionActive else {
			return Unmanaged.passUnretained(event)
		}

		switch keyCode {
		case kVK_Escape:
			setSessionActive(false)
			DispatchQueue.main.async { [onCancel] in
				MainActor.assumeIsolated {
					onCancel()
				}
			}
			return nil

		case kVK_Return, kVK_ANSI_KeypadEnter:
			setSessionActive(false)
			DispatchQueue.main.async { [onConfirm] in
				MainActor.assumeIsolated {
					onConfirm()
				}
			}
			return nil

		case kVK_DownArrow, kVK_RightArrow:
			DispatchQueue.main.async { [onStep] in
				MainActor.assumeIsolated {
					onStep(1)
				}
			}
			return nil

		case kVK_UpArrow, kVK_LeftArrow:
			DispatchQueue.main.async { [onStep] in
				MainActor.assumeIsolated {
					onStep(-1)
				}
			}
			return nil

		default:
			return Unmanaged.passUnretained(event)
		}
	}
}

private func cmdTabEventTapCallback(
	_ proxy: CGEventTapProxy,
	_ type: CGEventType,
	_ event: CGEvent,
	_ userInfo: UnsafeMutableRawPointer?
) -> Unmanaged<CGEvent>? {
	guard let userInfo else {
		return Unmanaged.passUnretained(event)
	}
	let state = Unmanaged<TapSharedState>.fromOpaque(userInfo).takeUnretainedValue()
	return state.handleEvent(type: type, event: event)
}

/// Active session-level `CGEventTap` that intercepts `Cmd+Tab` / `Cmd+Shift+Tab`
/// before macOS Dock receives them, enabling hold-to-cycle and fast blind switching.
///
/// Requires Accessibility permission. Under macOS Secure Event Input (for example,
/// password fields or Terminal Secure Keyboard Entry), the OS automatically bypasses
/// third-party event taps and falls back to the native App Switcher.
@MainActor
final class CmdTabInterceptor {
	private let sharedState: TapSharedState
	private var eventTap: CFMachPort?
	private var runLoopSource: CFRunLoopSource?
	private var isEnabled = false

	init(
		onStep: @escaping @MainActor (Int32) -> Void,
		onConfirm: @escaping @MainActor () -> Void,
		onCancel: @escaping @MainActor () -> Void
	) {
		self.sharedState = TapSharedState(
			onStep: onStep,
			onConfirm: onConfirm,
			onCancel: onCancel
		)
	}

	/// Enables or disables `Cmd+Tab` interception.
	///
	/// Returns `true` when the event tap is active (or disabled as requested),
	/// and `false` if enabling failed (typically because Accessibility permission
	/// has not yet been granted).
	@discardableResult
	func setEnabled(_ enabled: Bool) -> Bool {
		isEnabled = enabled
		if enabled {
			return startIfNeeded()
		} else {
			stopTap()
			return true
		}
	}

	/// Retries starting the event tap when enabled, typically called after
	/// Accessibility permission is granted at runtime.
	func refreshIfEnabled() {
		guard isEnabled else { return }
		_ = startIfNeeded()
	}

	/// Clears the active `Cmd+Tab` hold state when the session ends outside the
	/// tap (for example, clicking a row or clicking outside the panel).
	func endSession() {
		sharedState.setSessionActive(false)
	}

	/// Tears down the event tap completely before app termination.
	func stop() {
		isEnabled = false
		stopTap()
	}

	private func startIfNeeded() -> Bool {
		if let existing = eventTap {
			CGEvent.tapEnable(tap: existing, enable: true)
			return true
		}

		let mask: CGEventMask =
			(1 << CGEventType.keyDown.rawValue)
			| (1 << CGEventType.keyUp.rawValue)
			| (1 << CGEventType.flagsChanged.rawValue)

		let userInfo = Unmanaged.passUnretained(sharedState).toOpaque()
		guard
			let tap = CGEvent.tapCreate(
				tap: .cgSessionEventTap,
				place: .headInsertEventTap,
				options: .defaultTap,
				eventsOfInterest: mask,
				callback: cmdTabEventTapCallback,
				userInfo: userInfo
			)
		else {
			return false
		}

		guard let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0) else {
			CFMachPortInvalidate(tap)
			return false
		}

		sharedState.tap = tap
		eventTap = tap
		runLoopSource = source
		CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
		CGEvent.tapEnable(tap: tap, enable: true)
		return true
	}

	private func stopTap() {
		sharedState.setSessionActive(false)
		if let source = runLoopSource {
			CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes)
			runLoopSource = nil
		}
		if let tap = eventTap {
			CGEvent.tapEnable(tap: tap, enable: false)
			CFMachPortInvalidate(tap)
			eventTap = nil
		}
		sharedState.tap = nil
	}
}
