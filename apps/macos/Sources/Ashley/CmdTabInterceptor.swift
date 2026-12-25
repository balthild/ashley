import AppKit
import ApplicationServices
import Carbon
import Foundation
import os

/// Dedicated high-priority background RunLoop thread hosting `CmdTabInterceptor`'s
/// `CGEventTap` so main-thread UI layout stalls can never trigger `tapDisabledByTimeout`.
private final class EventTapThread: @unchecked Sendable {
	private var thread: Thread?
	private var runLoop: CFRunLoop?
	private var keepAlivePort: Port?

	func ensureRunLoop() -> CFRunLoop? {
		if let existing = runLoop {
			return existing
		}
		let ready = DispatchSemaphore(value: 0)
		let thread = Thread { [weak self] in
			let current = CFRunLoopGetCurrent()
			let port = NSMachPort()
			RunLoop.current.add(port, forMode: .common)
			self?.keepAlivePort = port
			self?.runLoop = current
			ready.signal()
			CFRunLoopRun()
		}
		thread.name = "com.balthild.ashley.cmd-tab-tap"
		thread.qualityOfService = .userInteractive
		self.thread = thread
		thread.start()
		ready.wait()
		return runLoop
	}

	func addSource(_ source: CFRunLoopSource) {
		guard let runLoop = ensureRunLoop() else { return }
		CFRunLoopAddSource(runLoop, source, .commonModes)
		CFRunLoopWakeUp(runLoop)
	}

	func removeSource(_ source: CFRunLoopSource) {
		guard let runLoop else { return }
		CFRunLoopRemoveSource(runLoop, source, .commonModes)
		CFRunLoopWakeUp(runLoop)
	}

	func stop() {
		if let runLoop {
			CFRunLoopStop(runLoop)
		}
		runLoop = nil
		keepAlivePort = nil
		thread = nil
	}
}

/// Shared state accessed from both the background `CGEventTap` thread and `@MainActor`.
///
/// Updates `sessionActive` synchronously inside the tap callback before queuing
/// `@MainActor` handlers so ultra-fast blind `Cmd+Tab` press-and-release pairs
/// stay strictly FIFO without dropping the Command-release confirmation.
private final class TapSharedState: @unchecked Sendable {
	private struct SendableMachPort: @unchecked Sendable {
		let port: CFMachPort
	}

	private struct LockedState: Sendable {
		var sessionActive = false
		var tap: SendableMachPort?
	}

	private static let relevantModifiers: CGEventFlags = [
		.maskCommand,
		.maskShift,
		.maskAlternate,
		.maskControl,
	]

	private let lock = OSAllocatedUnfairLock(initialState: LockedState())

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
		lock.withLock { $0.sessionActive }
	}

	func setSessionActive(_ active: Bool) {
		lock.withLock { $0.sessionActive = active }
	}

	func setTap(_ tap: CFMachPort?) {
		let wrapped = tap.map(SendableMachPort.init)
		lock.withLock { $0.tap = wrapped }
	}

	func handleEvent(type: CGEventType, event: CGEvent) -> Unmanaged<CGEvent>? {
		if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
			let tap = lock.withLock { $0.tap }?.port
			if let tap {
				CGEvent.tapEnable(tap: tap, enable: true)
			}
			return Unmanaged.passUnretained(event)
		}

		let flags = event.flags
		let mods = flags.intersection(Self.relevantModifiers)

		if type == .flagsChanged {
			let shouldConfirm = lock.withLock { state -> Bool in
				guard state.sessionActive && !flags.contains(.maskCommand) else { return false }
				state.sessionActive = false
				return true
			}
			if shouldConfirm {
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

/// Active session-level `CGEventTap` hosted on a dedicated background RunLoop
/// thread that intercepts `Cmd+Tab` / `Cmd+Shift+Tab` before macOS Dock receives
/// them, enabling hold-to-cycle and fast blind switching.
///
/// Requires Accessibility permission. Re-enables itself after system sleep/wake
/// and screen unlock, when macOS commonly disables third-party event taps. Under
/// macOS Secure Event Input (for example, password fields or Terminal Secure
/// Keyboard Entry), the OS automatically bypasses third-party event taps and
/// falls back to the native App Switcher.
@MainActor
final class CmdTabInterceptor {
	private static let wakeRecoveryFollowUpDelay: Duration = .seconds(3)

	private let sharedState: TapSharedState
	private let onSystemWakeOrUnlock: (@MainActor () -> Void)?
	private let tapThread = EventTapThread()
	private var eventTap: CFMachPort?
	private var runLoopSource: CFRunLoopSource?
	private var workspaceObservers: [NSObjectProtocol] = []
	private var distributedObservers: [NSObjectProtocol] = []
	private var wakeRecoveryTask: Task<Void, Never>?
	private var isEnabled = false

	init(
		onStep: @escaping @MainActor (Int32) -> Void,
		onConfirm: @escaping @MainActor () -> Void,
		onCancel: @escaping @MainActor () -> Void,
		onSystemWakeOrUnlock: (@MainActor () -> Void)? = nil
	) {
		self.sharedState = TapSharedState(
			onStep: onStep,
			onConfirm: onConfirm,
			onCancel: onCancel
		)
		self.onSystemWakeOrUnlock = onSystemWakeOrUnlock
		installWakeAndUnlockObservers()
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

	/// Retries starting or re-enabling the event tap when enabled, typically called
	/// after Accessibility permission is granted or after wake/unlock.
	func refreshIfEnabled() {
		guard isEnabled else { return }
		if let existing = eventTap {
			if !CGEvent.tapIsEnabled(tap: existing) {
				sharedState.setSessionActive(false)
				CGEvent.tapEnable(tap: existing, enable: true)
			}
		} else {
			_ = startIfNeeded()
		}
	}

	/// Clears the active `Cmd+Tab` hold state when the session ends outside the
	/// tap (for example, clicking a row or clicking outside the panel).
	func endSession() {
		sharedState.setSessionActive(false)
	}

	/// Tears down the event tap, wake observers, and background thread before termination.
	func stop() {
		isEnabled = false
		wakeRecoveryTask?.cancel()
		wakeRecoveryTask = nil
		for observer in workspaceObservers {
			NSWorkspace.shared.notificationCenter.removeObserver(observer)
		}
		workspaceObservers.removeAll()
		for observer in distributedObservers {
			DistributedNotificationCenter.default().removeObserver(observer)
		}
		distributedObservers.removeAll()
		stopTap()
		tapThread.stop()
	}

	private func installWakeAndUnlockObservers() {
		let workspaceCenter = NSWorkspace.shared.notificationCenter
		let wakeNames: [NSNotification.Name] = [
			NSWorkspace.didWakeNotification,
			NSWorkspace.screensDidWakeNotification,
		]
		for name in wakeNames {
			let observer = workspaceCenter.addObserver(forName: name, object: nil, queue: .main) {
				[weak self] _ in
				MainActor.assumeIsolated {
					self?.handleSystemWakeOrUnlock(scheduleFollowUp: true)
				}
			}
			workspaceObservers.append(observer)
		}

		let unlockObserver = DistributedNotificationCenter.default().addObserver(
			forName: Notification.Name("com.apple.screenIsUnlocked"),
			object: nil,
			queue: .main
		) { [weak self] _ in
			MainActor.assumeIsolated {
				self?.handleSystemWakeOrUnlock(scheduleFollowUp: false)
			}
		}
		distributedObservers.append(unlockObserver)
	}

	private func handleSystemWakeOrUnlock(scheduleFollowUp: Bool) {
		refreshIfEnabled()
		onSystemWakeOrUnlock?()
		guard scheduleFollowUp, isEnabled else { return }
		wakeRecoveryTask?.cancel()
		wakeRecoveryTask = Task { @MainActor [weak self] in
			try? await Task.sleep(for: Self.wakeRecoveryFollowUpDelay)
			guard let self, !Task.isCancelled else { return }
			self.refreshIfEnabled()
		}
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

		sharedState.setTap(tap)
		eventTap = tap
		runLoopSource = source
		tapThread.addSource(source)
		CGEvent.tapEnable(tap: tap, enable: true)
		return true
	}

	private func stopTap() {
		sharedState.setSessionActive(false)
		if let source = runLoopSource {
			tapThread.removeSource(source)
			runLoopSource = nil
		}
		if let tap = eventTap {
			CGEvent.tapEnable(tap: tap, enable: false)
			CFMachPortInvalidate(tap)
			eventTap = nil
		}
		sharedState.setTap(nil)
	}
}
