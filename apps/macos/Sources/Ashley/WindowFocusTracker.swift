import AppKit
import ApplicationServices
import AshleyBridge
import Foundation

/// Bridge passed as `AXObserver` `refcon` while a runloop source is attached on the main thread.
private final class ObserverCallbackContext: @unchecked Sendable {
	weak var tracker: WindowFocusTracker?
	let pid: pid_t

	init(tracker: WindowFocusTracker, pid: pid_t) {
		self.tracker = tracker
		self.pid = pid
	}
}

/// Transfers a newly created `AXObserver` and its `CFRunLoopSource` from the serial
/// AX worker queue back to `@MainActor` before attaching to the main runloop.
private final class PreparedObserver: @unchecked Sendable {
	let observer: AXObserver
	let source: CFRunLoopSource
	let context: ObserverCallbackContext
	let pid: pid_t

	init(
		observer: AXObserver,
		source: CFRunLoopSource,
		context: ObserverCallbackContext,
		pid: pid_t
	) {
		self.observer = observer
		self.source = source
		self.context = context
		self.pid = pid
	}
}

private func axWindowFocusCallback(
	_ observer: AXObserver,
	_ element: AXUIElement,
	_ notification: CFString,
	_ refcon: UnsafeMutableRawPointer?
) {
	guard let refcon else { return }
	let context = Unmanaged<ObserverCallbackContext>.fromOpaque(refcon).takeUnretainedValue()
	MainActor.assumeIsolated {
		context.tracker?.handleAXFocusNotification(for: context.pid)
	}
}

/// Event-driven tracker for OS focused-window transitions.
///
/// Subscribes to `NSWorkspace` application/Space switches and maintains a single
/// `AXObserver` attached only to the currently frontmost process (for intra-app
/// window switches and Finder Desktop focus changes). All cross-process
/// Accessibility IPC runs off `@MainActor` on a dedicated serial queue with
/// latest-request coalescing so idle wakeups stay minimal and hung apps never
/// stall UI responsiveness.
@MainActor
final class WindowFocusTracker {
	/// Bounds `AXObserverAddNotification` IPC against hung applications.
	private nonisolated static let axObserverTimeoutSecs: Float = 0.2
	/// Quiet window for collapsing multi-window raise bursts inside one process
	/// (for example, an app briefly focusing each sibling window ~29 ms apart).
	private static let intraAppSettleDelay: Duration = .milliseconds(60)

	private let ownPid: pid_t = ProcessInfo.processInfo.processIdentifier
	private let workerQueue = DispatchQueue(
		label: "com.balthild.ashley.window-focus",
		qos: .userInitiated
	)
	private let focusedSelfWindowId: () -> UInt64?
	private let onFocusedWindowChange: (UInt64?) -> Void
	private let onSpaceChange: () -> Void

	private var workspaceObservers: [NSObjectProtocol] = []
	private var activeObserver: PreparedObserver?
	private var settleTask: Task<Void, Never>?
	private var observerGeneration: UInt64 = 0
	private var queryGeneration: UInt64 = 0
	private var started = false

	init(
		focusedSelfWindowId: @escaping () -> UInt64?,
		onFocusedWindowChange: @escaping (UInt64?) -> Void,
		onSpaceChange: @escaping () -> Void = {}
	) {
		self.focusedSelfWindowId = focusedSelfWindowId
		self.onFocusedWindowChange = onFocusedWindowChange
		self.onSpaceChange = onSpaceChange
	}

	/// Starts workspace and frontmost-application focus monitoring and seeds
	/// the initial focused window.
	func start() {
		guard !started else { return }
		started = true

		let center = NSWorkspace.shared.notificationCenter
		let activationObserver = center.addObserver(
			forName: NSWorkspace.didActivateApplicationNotification,
			object: nil,
			queue: .main
		) { [weak self] notification in
			let activatedPid =
				(notification.userInfo?[NSWorkspace.applicationUserInfoKey]
				as? NSRunningApplication)?
				.processIdentifier
			MainActor.assumeIsolated {
				self?.handleFrontmostAppChanged(pid: activatedPid)
			}
		}
		let spaceObserver = center.addObserver(
			forName: NSWorkspace.activeSpaceDidChangeNotification,
			object: nil,
			queue: .main
		) { [weak self] _ in
			MainActor.assumeIsolated {
				self?.handleSpaceChanged()
			}
		}
		workspaceObservers = [activationObserver, spaceObserver]

		let currentPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
		handleFrontmostAppChanged(pid: currentPid)
	}

	/// Stops all workspace and Accessibility observers cleanly.
	func stop() {
		started = false
		for observer in workspaceObservers {
			NSWorkspace.shared.notificationCenter.removeObserver(observer)
		}
		workspaceObservers.removeAll()
		settleTask?.cancel()
		settleTask = nil
		detachAXObserver()
		queryGeneration &+= 1
	}

	/// Re-attaches the frontmost-process `AXObserver` after Accessibility
	/// permission is granted at runtime.
	func reattachIfNeeded() {
		guard started else { return }
		let currentPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
		attachAXObserverIfTrusted(for: currentPid)
		refreshFocusedWindow(for: currentPid)
	}

	/// Re-evaluates focus for Ashley's own standard windows (such as Settings)
	/// when they open, focus, minimize, deminiaturize, or close.
	func refreshSelfWindowFocus() {
		guard started else { return }
		settleTask?.cancel()
		settleTask = nil
		let currentPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
		if currentPid == ownPid {
			detachAXObserver()
			refreshFocusedWindow(for: ownPid)
		} else if let selfWindowId = focusedSelfWindowId(), NSApp.isActive {
			// During `.accessory` -> `.regular` promotion, `NSApp` can become active
			// one runloop turn before `NSWorkspace.frontmostApplication` updates.
			queryGeneration &+= 1
			detachAXObserver()
			onFocusedWindowChange(selfWindowId)
		}
	}

	fileprivate func handleAXFocusNotification(for pid: pid_t) {
		guard started, activeObserver?.pid == pid else { return }
		// Collapse rapid intra-app window-raise bursts so only the final resting
		// window commits to MRU instead of scrambling order with intermediate siblings.
		settleTask?.cancel()
		settleTask = Task { @MainActor [weak self] in
			try? await Task.sleep(for: Self.intraAppSettleDelay)
			guard let self, !Task.isCancelled, self.started, self.activeObserver?.pid == pid else {
				return
			}
			self.settleTask = nil
			self.refreshFocusedWindow(for: pid)
		}
	}

	private func handleFrontmostAppChanged(pid: pid_t?) {
		guard started else { return }
		settleTask?.cancel()
		settleTask = nil
		let resolvedPid = pid ?? NSWorkspace.shared.frontmostApplication?.processIdentifier
		attachAXObserverIfTrusted(for: resolvedPid)
		refreshFocusedWindow(for: resolvedPid)
	}

	private func handleSpaceChanged() {
		guard started else { return }
		settleTask?.cancel()
		settleTask = nil
		let currentPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
		if currentPid != activeObserver?.pid {
			attachAXObserverIfTrusted(for: currentPid)
		}
		refreshFocusedWindow(for: currentPid)
		onSpaceChange()
	}

	private func attachAXObserverIfTrusted(for pid: pid_t?) {
		guard let pid, pid > 0, pid != ownPid, platformIsAccessibilityTrusted() else {
			detachAXObserver()
			return
		}
		if activeObserver?.pid == pid {
			return
		}

		detachAXObserver()
		let generation = observerGeneration
		let context = ObserverCallbackContext(tracker: self, pid: pid)

		workerQueue.async { [weak self] in
			var rawObserver: AXObserver?
			let createErr = AXObserverCreate(pid, axWindowFocusCallback, &rawObserver)
			guard createErr == .success, let observer = rawObserver else { return }

			let appElement = AXUIElementCreateApplication(pid)
			AXUIElementSetMessagingTimeout(appElement, Self.axObserverTimeoutSecs)

			let refcon = Unmanaged.passUnretained(context).toOpaque()
			let focusedErr = AXObserverAddNotification(
				observer,
				appElement,
				kAXFocusedWindowChangedNotification as CFString,
				refcon
			)
			let mainErr = AXObserverAddNotification(
				observer,
				appElement,
				kAXMainWindowChangedNotification as CFString,
				refcon
			)
			let createdErr = AXObserverAddNotification(
				observer,
				appElement,
				kAXWindowCreatedNotification as CFString,
				refcon
			)
			guard focusedErr == .success || mainErr == .success || createdErr == .success else {
				return
			}

			let source = AXObserverGetRunLoopSource(observer)
			let prepared = PreparedObserver(
				observer: observer,
				source: source,
				context: context,
				pid: pid
			)
			DispatchQueue.main.async {
				MainActor.assumeIsolated {
					guard let self, self.started, self.observerGeneration == generation else {
						return
					}
					self.activeObserver = prepared
					CFRunLoopAddSource(CFRunLoopGetMain(), prepared.source, .defaultMode)
					// Re-probe focus once attached so newly launched apps whose first window
					// appeared right after activation are captured immediately.
					if NSWorkspace.shared.frontmostApplication?.processIdentifier == pid {
						self.refreshFocusedWindow(for: pid)
					}
				}
			}
		}
	}

	private func detachAXObserver() {
		observerGeneration &+= 1
		if let existing = activeObserver {
			CFRunLoopRemoveSource(CFRunLoopGetMain(), existing.source, .defaultMode)
			activeObserver = nil
		}
	}

	private func refreshFocusedWindow(for pid: pid_t?) {
		queryGeneration &+= 1
		let generation = queryGeneration

		guard let pid, pid > 0 else {
			onFocusedWindowChange(nil)
			return
		}

		if pid == ownPid {
			onFocusedWindowChange(focusedSelfWindowId())
			return
		}

		let targetPid = UInt32(pid)
		workerQueue.async { [weak self] in
			let focusedWindowId = platformFocusedWindowId(pid: targetPid)
			DispatchQueue.main.async {
				MainActor.assumeIsolated {
					guard let self, self.started, self.queryGeneration == generation else {
						return
					}
					self.onFocusedWindowChange(focusedWindowId)
				}
			}
		}
	}
}
