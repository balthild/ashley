import AppKit
import AshleyBridge
import Carbon.HIToolbox
import Foundation
import Observation
import os

/// Dedicated serial background worker for offline dictionary lookups.
///
/// Runs queries immediately with zero debounce while coalescing rapid typing
/// bursts: queued requests superseded by a newer `requestId` are skipped before
/// invoking `DictionaryServices` / `NSSpellChecker`, avoiding both fixed sleep
/// latency and concurrent XPC/dictionary lock contention.
private final class DictionaryLookupWorker: Sendable {
	private let queue = DispatchQueue(
		label: "com.balthild.ashley.dictionary",
		qos: .userInitiated
	)
	private let latestRequestId = OSAllocatedUnfairLock<UInt64>(initialState: 0)

	func warmUp() {
		queue.async(qos: .utility) {
			platformWarmUpDictionary()
		}
	}

	func cancelPending() {
		latestRequestId.withLock { $0 = 0 }
	}

	func lookup(
		requestId: UInt64,
		query: String,
		limit: UInt32,
		completion: @escaping @Sendable (Result<[DictEntry], Error>) -> Void
	) {
		latestRequestId.withLock { $0 = requestId }
		queue.async { [latestRequestId] in
			guard latestRequestId.withLock({ $0 == requestId }) else { return }
			let result = Result { try platformLookupDictionary(query: query, limit: limit) }
			guard latestRequestId.withLock({ $0 == requestId }) else { return }
			completion(result)
		}
	}
}

/// Dedicated serial worker for Accessibility window-focus actions.
///
/// Coalesces rapid back-to-back blind `Cmd+Tab` switches so an older queued
/// focus request cannot race with or overwrite a newer target window.
private final class WindowFocusExecutor: Sendable {
	private let queue = DispatchQueue(
		label: "com.balthild.ashley.window-focus-exec",
		qos: .userInitiated
	)
	private let latestRequestId = OSAllocatedUnfairLock<UInt64>(initialState: 0)

	func execute(
		effect: Effect,
		completion: @escaping @Sendable (Error?) -> Void
	) {
		let requestId = latestRequestId.withLock { current -> UInt64 in
			let next = current &+ 1
			current = next
			return next
		}
		queue.async { [latestRequestId] in
			guard latestRequestId.withLock({ $0 == requestId }) else { return }
			do {
				try platformExecuteEffect(effect: effect)
				guard latestRequestId.withLock({ $0 == requestId }) else { return }
				completion(nil)
			} catch {
				guard latestRequestId.withLock({ $0 == requestId }) else { return }
				completion(error)
			}
		}
	}

	func executeOnMain(_ action: @escaping @MainActor () -> Void) {
		let requestId = latestRequestId.withLock { current -> UInt64 in
			let next = current &+ 1
			current = next
			return next
		}
		DispatchQueue.main.async { [latestRequestId] in
			MainActor.assumeIsolated {
				guard latestRequestId.withLock({ $0 == requestId }) else { return }
				action()
			}
		}
	}
}

/// Observes OS keyboard input source changes while an auto-switched panel session is open.
///
/// Pairs Carbon TIS distributed notifications (`.deliverImmediately` so inactive `.accessory`
/// delivery is never coalesced) with in-process `NSTextInputContext` change notifications for
/// low-latency detection of rapid switch-away-and-back sequences.
@MainActor
private final class InputSourceObserver: NSObject {
	private static let tisChangedNotification = Notification.Name(
		kTISNotifySelectedKeyboardInputSourceChanged as String
	)

	private let onChange: @MainActor () -> Void
	private var isObserving = false

	init(onChange: @escaping @MainActor () -> Void) {
		self.onChange = onChange
	}

	deinit {
		DistributedNotificationCenter.default().removeObserver(self)
		NotificationCenter.default.removeObserver(self)
	}

	func start() {
		guard !isObserving else { return }
		isObserving = true
		DistributedNotificationCenter.default().addObserver(
			self,
			selector: #selector(handleNotification(_:)),
			name: Self.tisChangedNotification,
			object: nil,
			suspensionBehavior: .deliverImmediately
		)
		NotificationCenter.default.addObserver(
			self,
			selector: #selector(handleNotification(_:)),
			name: NSTextInputContext.keyboardSelectionDidChangeNotification,
			object: nil
		)
	}

	func stop() {
		guard isObserving else { return }
		isObserving = false
		DistributedNotificationCenter.default().removeObserver(
			self,
			name: Self.tisChangedNotification,
			object: nil
		)
		NotificationCenter.default.removeObserver(
			self,
			name: NSTextInputContext.keyboardSelectionDidChangeNotification,
			object: nil
		)
	}

	@objc private nonisolated func handleNotification(_ notification: Notification) {
		if Thread.isMainThread {
			MainActor.assumeIsolated {
				guard self.isObserving else { return }
				self.onChange()
			}
		} else {
			DispatchQueue.main.async { [weak self] in
				MainActor.assumeIsolated {
					guard let self, self.isObserving else { return }
					self.onChange()
				}
			}
		}
	}
}

/// Bridges background `FSEvents` application-directory notifications from Rust
/// (`AppDirectoryWatcher`) onto `@MainActor`.
private final class AppDirectoryChangeBridge: AppChangeObserver {
	private let onChange: @Sendable ([String], Bool) -> Void

	init(onChange: @escaping @Sendable ([String], Bool) -> Void) {
		self.onChange = onChange
	}

	func onAppsChanged(changedAppPaths: [String], fullRescan: Bool) {
		onChange(changedAppPaths, fullRescan)
	}
}

/// Thin `@MainActor` coordinator bridging `LauncherSession` (Rust state machine)
/// to native AppKit/SwiftUI views and `ashley-platform` background adapters.
///
/// Owns no ranking, prefix parsing, or action rules: it forwards `InputEvent`s
/// to Rust, publishes the resulting `ViewState`, and executes returned `Effect`s.
@MainActor
@Observable
final class LauncherController {
	/// Maximum time `showPanel()` waits for a fresh window enumeration before
	/// falling back to synchronous `CGWindowList` pruning and showing the panel.
	private static let showRefreshBudget: Duration = .milliseconds(45)
	/// Delay before displaying the panel on the first `Cmd+Tab` press so fast
	/// blind switches (releasing `Cmd` quickly) complete without flashing UI.
	private static let quickSwitcherShowDelay: Duration = .milliseconds(100)
	private static let logger = Logger(subsystem: "com.balthild.ashley", category: "launcher")

	private let session: LauncherSession
	private let dictionaryWorker = DictionaryLookupWorker()
	private let windowFocusExecutor = WindowFocusExecutor()

	private(set) var viewState: ViewState
	private(set) var config: Config
	private(set) var accessibilityTrusted: Bool
	private(set) var screenRecordingGranted: Bool
	private(set) var fullDiskAccessGranted: Bool
	private(set) var footerMenuOpen = false

	private var fileSearchTask: Task<Void, Never>?
	private var exchangeRatesTask: Task<Void, Never>?
	private var refreshAppsTask: Task<Void, Never>?
	private var refreshSystemSettingsTask: Task<Void, Never>?
	private var refreshWindowsTask: Task<Void, Never>?
	private var refreshFocusTask: Task<Void, Never>?
	private var refreshDisksTask: Task<Void, Never>?
	private var pendingShowTask: Task<Void, Never>?
	private var quickSwitcherShowTask: Task<Void, Never>?
	private var workspaceVolumeObservers: [NSObjectProtocol] = []
	private var appDirectoryWatcher: AppDirectoryWatcher?
	private var windowFocusTracker: WindowFocusTracker?
	private var inputSourceObserver: InputSourceObserver?
	private struct PendingInputSourceRestore {
		let previousSourceId: String
		let expectedCurrentSourceId: String
	}

	private var windowRefreshGeneration: UInt64 = 0
	private var pendingShowGeneration: UInt64?
	private var pendingShowWindows: [IndexRecord]?
	private var pendingShowFocus: UInt64??
	private var pendingInputSourceRestore: PendingInputSourceRestore?
	private var quickSwitcherActive = false
	private var quickSwitcherPanelShown = false
	private var actionMenuWasOpenOnPanelMouseDown = false
	private var footerMenuWasOpenOnPanelMouseDown = false

	var isPanelOnActiveSpace: (() -> Bool)?
	var isPanelHideTeardownPending: (() -> Bool)?
	var onPanelVisibilityChange: ((Bool) -> Void)?
	var onPanelLayoutChange: ((ViewState, Config) -> Void)?
	var onMeasuredListHeightChange: ((CGFloat, ListLayoutKey) -> Void)?
	var onHotkeyChange: ((String) -> Void)?
	var onReplaceWindowSwitcherChange: ((Bool) -> Void)?
	var onShowStatusBarIconChange: ((Bool) -> Void)?
	var onQuickSwitcherSessionEnded: (() -> Void)?
	var onAccessibilityTrustedChanged: ((Bool) -> Void)?
	var onFooterMenuVisibilityChange: ((Bool) -> Void)?
	var onSettingsOpen: ((String?) -> Void)?
	var onSettingsClose: (() -> Void)?
	var openSelfWindowsProvider: (() -> [SelfWindow])?
	var focusedSelfWindowIdProvider: (() -> UInt64?)?
	var onFocusSelfWindow: ((UInt64) -> Bool)?
	#if DEBUG
		var onRestartToRelease: ((URL) -> Void)?
	#endif

	init(session: LauncherSession = LauncherSession.openPersisted()) {
		self.session = session
		self.viewState = session.viewState()
		self.config = session.config()
		self.accessibilityTrusted = platformIsAccessibilityTrusted()
		self.screenRecordingGranted = platformIsScreenRecordingGranted()
		self.fullDiskAccessGranted = platformIsFullDiskAccessGranted()
	}

	/// Current Unix timestamp in seconds for deterministic Rust frecency updates.
	static func nowSecs() -> UInt64 {
		UInt64(max(0, Date().timeIntervalSince1970))
	}

	/// Performs initial discovery of installed applications, system settings, open windows,
	/// removable disks, and input sources, starts live directory/focus/volume monitoring,
	/// and pre-warms offline dictionary indices in the background.
	func bootstrapIndex() {
		installVolumeObservers()
		startAppDirectoryWatching()
		startWindowFocusTracking()
		session.startFileIndex()
		refreshInputSources()
		refreshApps()
		refreshSystemSettings()
		refreshWindows()
		refreshDisks()
		dictionaryWorker.warmUp()
	}

	/// Stops workspace/filesystem observers and cancels background refresh tasks before termination.
	func stopMonitoring() {
		for observer in workspaceVolumeObservers {
			NSWorkspace.shared.notificationCenter.removeObserver(observer)
		}
		workspaceVolumeObservers.removeAll()
		appDirectoryWatcher?.stop()
		appDirectoryWatcher = nil
		session.stopFileIndex()
		windowFocusTracker?.stop()
		windowFocusTracker = nil
		stopInputSourceMonitoring()
		inputSourceObserver = nil
		cancelWindowRefreshAndPendingShow()
		quickSwitcherShowTask?.cancel()
		quickSwitcherShowTask = nil
		refreshAppsTask?.cancel()
		refreshAppsTask = nil
		refreshSystemSettingsTask?.cancel()
		refreshSystemSettingsTask = nil
		refreshDisksTask?.cancel()
		refreshDisksTask = nil
	}

	/// Refreshes the list of enabled macOS keyboard input sources for Settings.
	func refreshInputSources() {
		dispatch(.inputSourcesUpdated(sources: platformListInputSources()))
	}

	private func startInputSourceMonitoring() {
		if inputSourceObserver == nil {
			inputSourceObserver = InputSourceObserver { [weak self] in
				self?.handleObservedInputSourceChange()
			}
		}
		inputSourceObserver?.start()
	}

	private func stopInputSourceMonitoring() {
		inputSourceObserver?.stop()
	}

	private func handleObservedInputSourceChange() {
		guard viewState.visible else {
			stopInputSourceMonitoring()
			return
		}
		guard let currentSource = platformCurrentInputSource() else { return }
		if session.recordInputSourceChange(sourceId: currentSource) {
			stopInputSourceMonitoring()
		}
	}

	/// Shows the launcher panel after briefly awaiting a fresh open-window
	/// snapshot so the first visible frame does not flash closed windows.
	///
	/// If full Accessibility enumeration finishes within `showRefreshBudget`,
	/// the panel opens directly with the fresh list. If a slow application
	/// exceeds the budget, closed windows are synchronously pruned via
	/// WindowServer (`CGWindowListCopyWindowInfo`) before showing, and the
	/// full AX snapshot still updates the visible panel once it finishes.
	func showPanel() {
		if quickSwitcherActive {
			endQuickSwitcherState(notifyInterceptor: true)
		}
		if viewState.visible {
			refreshPermissions()
			refreshWindows()
			onPanelVisibilityChange?(true)
			return
		}
		if pendingShowGeneration != nil {
			return
		}

		refreshPermissions()
		let frontmostPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
		let ownPid = ProcessInfo.processInfo.processIdentifier
		let selfWindows = openSelfWindowsSnapshot()
		let focusedSelfWindowId = (frontmostPid == ownPid) ? focusedSelfWindowIdProvider?() : nil

		windowRefreshGeneration &+= 1
		let generation = windowRefreshGeneration
		pendingShowGeneration = generation
		pendingShowWindows = nil
		pendingShowFocus = nil

		refreshWindowsTask?.cancel()
		refreshFocusTask?.cancel()
		pendingShowTask?.cancel()

		let fetchTask = Task.detached(priority: .userInitiated) {
			platformEnumerateWindows(selfWindows: selfWindows)
		}
		let focusTask = Task.detached(priority: .userInitiated) { () -> UInt64? in
			guard let frontmostPid, frontmostPid > 0 else {
				return nil
			}
			if frontmostPid == ownPid {
				return focusedSelfWindowId
			}
			return platformFocusedWindowId(pid: UInt32(frontmostPid))
		}

		pendingShowTask = Task { @MainActor [weak self] in
			try? await Task.sleep(for: Self.showRefreshBudget)
			guard let self, !Task.isCancelled else { return }
			self.presentPanel(generation: generation)
		}

		refreshFocusTask = Task { @MainActor [weak self] in
			let focusedWindowId = await focusTask.value
			guard let self, !Task.isCancelled, self.windowRefreshGeneration == generation else {
				return
			}
			if self.pendingShowGeneration == generation {
				self.pendingShowFocus = .some(focusedWindowId)
				if self.pendingShowWindows != nil {
					self.presentPanel(generation: generation)
				}
			} else {
				self.recordWindowFocus(focusedWindowId)
			}
		}

		refreshWindowsTask = Task { @MainActor [weak self] in
			let items = await fetchTask.value
			guard let self, !Task.isCancelled, self.windowRefreshGeneration == generation else {
				return
			}
			if self.pendingShowGeneration == generation {
				self.pendingShowWindows = items
				if self.pendingShowFocus != nil {
					self.presentPanel(generation: generation)
				}
			} else {
				self.dispatch(.windowsUpdated(items: items, nowSecs: Self.nowSecs()))
			}
		}
	}

	/// Hides the launcher panel and updates Rust state.
	func hidePanel() {
		let wasQuickSwitcher = quickSwitcherActive
		let wasPanelVisiblyShown = !wasQuickSwitcher || quickSwitcherPanelShown
		endQuickSwitcherState(notifyInterceptor: true)
		clearMainPanelMouseDownState()
		closeFooterMenu()
		cancelPendingShow()
		cancelAsyncQueries()
		stopInputSourceMonitoring()
		if viewState.visible {
			dispatch(.panelHidden)
			if wasPanelVisiblyShown, let onPanelVisibilityChange {
				onPanelVisibilityChange(false)
			} else {
				flushPendingInputSourceRestoreIfReady()
			}
		} else {
			flushPendingInputSourceRestoreIfReady()
		}
	}

	/// Flushes any input-source restore queued during dismissal once `LauncherPanel`
	/// has ordered out and cleared its hidden field-editor state.
	func completePanelHideTeardown() {
		flushPendingInputSourceRestoreIfReady()
	}

	private func flushPendingInputSourceRestoreIfReady() {
		guard !viewState.visible,
			pendingShowGeneration == nil,
			isPanelHideTeardownPending?() != true,
			let pending = pendingInputSourceRestore
		else {
			return
		}
		pendingInputSourceRestore = nil
		do {
			try platformExecuteEffect(
				effect: .restoreInputSource(
					previousSourceId: pending.previousSourceId,
					expectedCurrentSourceId: pending.expectedCurrentSourceId
				)
			)
		} catch {
			// Keep panel teardown non-blocking if an input source switch fails.
		}
	}

	/// Steps the hold-and-release quick window switcher (`Cmd+Tab` / `Cmd+Shift+Tab`).
	///
	/// On the first press, reconciles closed windows, newly opened foreground windows,
	/// and active focus synchronously via a ~1–2 ms WindowServer snapshot, and defers
	/// displaying the panel for `quickSwitcherShowDelay` so rapid blind switches
	/// complete without flashing UI. Subsequent steps reveal the panel immediately.
	func stepQuickWindowSwitcher(delta: Int32) {
		let now = Self.nowSecs()
		if !quickSwitcherActive {
			cancelPendingShow()
			cancelAsyncQueries()
			quickSwitcherActive = true
			quickSwitcherPanelShown = viewState.visible

			syncWindowsFromFastSnapshot(includeFocus: true, now: now)
			dispatch(.windowSwitcherStep(delta: delta, nowSecs: now))

			if quickSwitcherPanelShown {
				onPanelLayoutChange?(viewState, config)
			} else {
				quickSwitcherShowTask?.cancel()
				quickSwitcherShowTask = Task { @MainActor [weak self] in
					try? await Task.sleep(for: Self.quickSwitcherShowDelay)
					guard let self, !Task.isCancelled else { return }
					self.revealQuickSwitcherPanelIfNeeded()
				}
			}

			// Refresh titles, off-Space/minimized windows, and bilingual aliases in the
			// background without delaying or being cancelled by blind switches.
			refreshWindows()
			return
		}

		dispatch(.windowSwitcherStep(delta: delta, nowSecs: now))
		revealQuickSwitcherPanelIfNeeded()
	}

	/// Confirms the currently highlighted window when releasing `Cmd` (or pressing Return)
	/// during a quick window switcher session.
	func confirmQuickWindowSwitcher() {
		guard quickSwitcherActive else { return }
		cancelPendingShow()
		dispatch(.confirm(nowSecs: Self.nowSecs()))
		if quickSwitcherActive {
			let shouldHideWindow = quickSwitcherPanelShown
			endQuickSwitcherState(notifyInterceptor: false)
			if shouldHideWindow {
				onPanelVisibilityChange?(false)
			}
		}
	}

	/// Cancels an active quick window switcher session (for example, on Escape)
	/// without switching windows.
	func cancelQuickWindowSwitcher() {
		guard quickSwitcherActive else { return }
		cancelPendingShow()
		dispatch(.cancel)
		if quickSwitcherActive {
			let shouldHideWindow = quickSwitcherPanelShown
			endQuickSwitcherState(notifyInterceptor: false)
			if shouldHideWindow {
				onPanelVisibilityChange?(false)
			}
		}
	}

	/// Toggles panel visibility (bound to the global hotkey).
	///
	/// If the panel is still marked visible on another Space (before macOS delivers
	/// `activeSpaceDidChangeNotification`), re-summon it on the active Space rather
	/// than hiding it off-Space.
	func togglePanel() {
		if pendingShowGeneration != nil {
			hidePanel()
			return
		}
		if viewState.visible {
			if isPanelOnActiveSpace?() == false {
				hidePanel()
				showPanel()
			} else {
				hidePanel()
			}
		} else {
			showPanel()
		}
	}

	/// Refreshes cached macOS permission flags used by the panel and Settings window.
	func refreshPermissions() {
		let wasTrusted = accessibilityTrusted
		let wasFullDiskAccessGranted = fullDiskAccessGranted
		accessibilityTrusted = platformIsAccessibilityTrusted()
		screenRecordingGranted = platformIsScreenRecordingGranted()
		fullDiskAccessGranted = platformIsFullDiskAccessGranted()
		if !wasTrusted && accessibilityTrusted {
			windowFocusTracker?.reattachIfNeeded()
			onAccessibilityTrustedChanged?(true)
		}
		if !wasFullDiskAccessGranted && fullDiskAccessGranted {
			session.refreshFileIndex()
		}
	}

	/// Prompts macOS for Accessibility permission and refreshes trust state.
	func requestAccessibilityPermission() {
		accessibilityTrusted = platformRequestAccessibilityPermission()
		if accessibilityTrusted {
			windowFocusTracker?.reattachIfNeeded()
			onAccessibilityTrustedChanged?(true)
			refreshWindows()
		}
	}

	/// Prompts macOS for Screen Recording permission and refreshes grant state.
	func requestScreenRecordingPermission() {
		screenRecordingGranted = platformRequestScreenRecordingPermission()
		if screenRecordingGranted {
			refreshWindows()
		}
	}

	/// Reports measured vertical height of `ResultListView` content so the panel
	/// can size to fit short result sets up to its maximum height cap.
	func reportListContentHeight(_ height: CGFloat, key: ListLayoutKey) {
		onMeasuredListHeightChange?(height, key)
	}

	/// Records whether floating child menus were open when a mouse-down landed on
	/// the main panel so clicking a footer button does not double-fire after
	/// `windowDidResignKey` dismisses the menu.
	func noteMainPanelMouseDown(actionMenuWasOpen: Bool, footerMenuWasOpen: Bool) {
		actionMenuWasOpenOnPanelMouseDown = actionMenuWasOpen
		footerMenuWasOpenOnPanelMouseDown = footerMenuWasOpen
	}

	/// Resets per-click menu state after mouse-up finishes dispatching.
	func clearMainPanelMouseDownState() {
		actionMenuWasOpenOnPanelMouseDown = false
		footerMenuWasOpenOnPanelMouseDown = false
	}

	/// Toggles the floating bottom-left footer app menu panel.
	func toggleFooterMenu() {
		let menuWasOpen = footerMenuWasOpenOnPanelMouseDown
		footerMenuWasOpenOnPanelMouseDown = false
		if menuWasOpen || footerMenuOpen {
			closeFooterMenu()
			return
		}
		if viewState.actionMenu.open {
			dispatch(.cancel)
		}
		footerMenuOpen = true
		onFooterMenuVisibilityChange?(true)
	}

	/// Closes the floating bottom-left footer app menu panel if open.
	func closeFooterMenu() {
		guard footerMenuOpen else { return }
		footerMenuOpen = false
		onFooterMenuVisibilityChange?(false)
	}

	/// Executes an item chosen from the floating bottom-left footer app menu.
	func triggerFooterMenuItem(_ item: FooterMenuItem) {
		closeFooterMenu()
		switch item {
		case .settings:
			openSettings(group: nil, hideLauncher: true)
		case .about:
			openSettings(group: "about", hideLauncher: true)
		case .quit:
			NSApp.terminate(nil)
		#if DEBUG
			case .restartToRelease:
				if let targetURL = ReleaseAppLocator.installedReleaseURL() {
					onRestartToRelease?(targetURL)
				}
		#endif
		}
	}

	/// Dispatches the semantic action for a clicked footer button.
	func activateFooterAction(_ action: FooterAction) {
		let menuWasOpen = actionMenuWasOpenOnPanelMouseDown
		actionMenuWasOpenOnPanelMouseDown = false
		closeFooterMenu()
		switch action {
		case .triggerAction(let actionId):
			dispatch(.triggerAction(actionId: actionId, nowSecs: Self.nowSecs()))
		case .completePath:
			dispatch(.completeSelection(nowSecs: Self.nowSecs()))
		case .toggleActionMenu:
			if menuWasOpen {
				if viewState.actionMenu.open {
					dispatch(.cancel)
				}
			} else {
				dispatch(.toggleActionMenu)
			}
		}
	}

	/// Opens the settings window (optionally selecting a specific tab such as `"about"`).
	func openSettings(group: String? = nil, hideLauncher: Bool = false) {
		dispatch(.openSettings(group: group))
		if hideLauncher {
			hidePanel()
		}
	}

	/// Sends one `InputEvent` to `LauncherSession` and executes all emitted `Effect`s.
	func dispatch(_ event: InputEvent) {
		let wasVisible = viewState.visible
		let previousHotkey = config.hotkey
		let previousReplaceSwitcher = config.replaceSystemWindowSwitcher
		let previousShowStatusBarIcon = config.showStatusBarIcon

		let output = session.step(event: event)
		self.viewState = output.view
		for effect in output.effects {
			if case .persistConfig(let updated) = effect {
				self.config = updated
			}
		}

		if output.view.actionMenu.open || !output.view.visible || output.view.windowTier != .expanded {
			closeFooterMenu()
		}

		// Defer initial sizing on hidden -> visible transitions to `onPanelVisibilityChange(true)`
		// so sizing and cursor-screen positioning coalesce into a single `setFrame`, and skip
		// offscreen layout work while a blind `Cmd+Tab` reveal is still deferred.
		if wasVisible && output.view.visible && (!quickSwitcherActive || quickSwitcherPanelShown) {
			onPanelLayoutChange?(output.view, self.config)
		}
		if self.config.hotkey != previousHotkey {
			onHotkeyChange?(self.config.hotkey)
		}
		if self.config.replaceSystemWindowSwitcher != previousReplaceSwitcher {
			onReplaceWindowSwitcherChange?(self.config.replaceSystemWindowSwitcher)
		}
		if self.config.showStatusBarIcon != previousShowStatusBarIcon {
			onShowStatusBarIconChange?(self.config.showStatusBarIcon)
		}

		for effect in output.effects {
			handleEffect(effect)
		}
	}

	private func handleEffect(_ effect: Effect) {
		switch effect {
		case .hidePanel:
			let wasQuickSwitcher = quickSwitcherActive
			let shouldHideWindow = !wasQuickSwitcher || quickSwitcherPanelShown
			endQuickSwitcherState(notifyInterceptor: true)
			clearMainPanelMouseDownState()
			closeFooterMenu()
			cancelPendingShow()
			cancelAsyncQueries()
			stopInputSourceMonitoring()
			if shouldHideWindow, let onPanelVisibilityChange {
				onPanelVisibilityChange(false)
			} else {
				flushPendingInputSourceRestoreIfReady()
			}

		case .openSettingsWindow(let group):
			onSettingsOpen?(group)

		case .closeSettingsWindow:
			onSettingsClose?()

		case .refreshIndex:
			IconCache.shared.invalidateAllApps()
			session.refreshFileIndex()
			refreshApps()
			refreshSystemSettings()
			refreshWindows()
			refreshDisks()

		case .refreshDisks:
			refreshDisks()

		case .ejectDisk, .ejectAllDisks:
			Task { @MainActor [weak self] in
				let errorDetail: String? = await Task.detached(priority: .userInitiated) {
					do {
						try platformExecuteEffect(effect: effect)
						return nil
					} catch {
						return error.localizedDescription
					}
				}.value
				if let errorDetail {
					Self.logger.error("Disk eject failed: \(errorDetail, privacy: .public)")
					NSSound.beep()
				}
				self?.refreshDisks()
			}

		case .fetchExchangeRates:
			fetchExchangeRates()

		case .persistConfig(let updated):
			let session = self.session
			Task.detached(priority: .utility) {
				try? platformSaveConfig(config: updated)
				session.reconfigureFileIndex()
			}

		case .persistFrecency:
			let session = self.session
			Task.detached(priority: .utility) {
				try? session.saveFrecency()
			}

		case .persistHistory:
			let session = self.session
			Task.detached(priority: .utility) {
				try? session.saveHistory()
			}

		case .searchFiles(let requestId, let query, let paths, let excludedPaths, let limit):
			fileSearchTask?.cancel()
			let session = self.session
			fileSearchTask = Task { @MainActor [weak self] in
				try? await Task.sleep(for: .milliseconds(15))
				guard !Task.isCancelled else { return }
				let items = await Task.detached(priority: .userInitiated) {
					session.searchFiles(
						query: query,
						paths: paths,
						excludedPaths: excludedPaths,
						limit: limit
					)
				}.value
				guard !Task.isCancelled else { return }
				self?.dispatch(
					.fileSearchResults(
						requestId: requestId,
						items: items,
						nowSecs: Self.nowSecs()
					)
				)
			}

		case .matchFilePath(let requestId, let query, let limit):
			fileSearchTask?.cancel()
			fileSearchTask = Task { @MainActor [weak self] in
				let result = await Task.detached(priority: .userInitiated) {
					platformMatchFilePath(query: query, limit: limit)
				}.value
				guard !Task.isCancelled else { return }
				self?.dispatch(
					.filePathResults(
						requestId: requestId,
						kind: result.kind,
						homeDir: result.homeDir,
						items: result.items,
						nowSecs: Self.nowSecs()
					)
				)
			}

		case .queryDictionary(let requestId, let query, let limit):
			dictionaryWorker.lookup(requestId: requestId, query: query, limit: limit) {
				[weak self] result in
				Task { @MainActor [weak self] in
					guard let self else { return }
					switch result {
					case .success(let entries):
						self.dispatch(
							.dictionaryResults(requestId: requestId, entries: entries, error: nil)
						)
					case .failure(let error):
						self.dispatch(
							.dictionaryResults(
								requestId: requestId,
								entries: [],
								error: error.localizedDescription
							)
						)
					}
				}
			}

		case .focusWindow(let windowId, let pid):
			if pid == UInt32(ProcessInfo.processInfo.processIdentifier) {
				// Defer one runloop turn so `Effect::HidePanel` orders `LauncherPanel` out
				// before activating `SettingsWindow` (including cross-Space switches), while
				// sharing `WindowFocusExecutor`'s generation counter with external AX focus.
				windowFocusExecutor.executeOnMain { [weak self] in
					guard let self else { return }
					if self.onFocusSelfWindow?(windowId) == true {
						self.recordWindowFocus(windowId)
					}
				}
				return
			}
			// Run Accessibility window-focus IPC off `@MainActor` on a serialized
			// coalescing queue so `Effect::HidePanel` orders the panel out immediately
			// and back-to-back blind `Cmd+Tab` switches never race out of order.
			windowFocusExecutor.execute(effect: effect) { [weak self] focusError in
				DispatchQueue.main.async {
					MainActor.assumeIsolated {
						guard let self else { return }
						if let focusError {
							if case PlatformError.AccessibilityRequired = focusError {
								self.accessibilityTrusted = platformRequestAccessibilityPermission()
							}
							NSRunningApplication(processIdentifier: pid_t(pid))?.activate()
						} else {
							self.recordWindowFocus(windowId)
						}
					}
				}
			}

		case .copyText(let text):
			let pasteboard = NSPasteboard.general
			pasteboard.clearContents()
			pasteboard.setString(text, forType: .string)

		case .launchApp(let path, let bundleId):
			launchApplication(path: path, bundleId: bundleId)

		case .openFile(let path):
			let url = URL(fileURLWithPath: path)
			NSWorkspace.shared.open(url, configuration: NSWorkspace.OpenConfiguration())

		case .openUrl(let urlString):
			if let url = URL(string: urlString) {
				NSWorkspace.shared.open(url, configuration: NSWorkspace.OpenConfiguration())
			} else {
				Task.detached(priority: .userInitiated) {
					try? platformExecuteEffect(effect: effect)
				}
			}

		case .revealFile(let path):
			NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])

		case .selectInputSource:
			do {
				try platformExecuteEffect(effect: effect)
				startInputSourceMonitoring()
			} catch {
				// Keep panel interactions non-blocking if an input source switch fails.
			}

		case .restoreInputSource(let previousSourceId, let expectedCurrentSourceId):
			stopInputSourceMonitoring()
			// Defer restoring the previous OS input source until `LauncherPanel` has
			// ordered out and resigned key focus so `IMKServer` / `SystemUIServer` IPC
			// does not run on the synchronous dismissal frame.
			pendingInputSourceRestore = PendingInputSourceRestore(
				previousSourceId: previousSourceId,
				expectedCurrentSourceId: expectedCurrentSourceId
			)
		}
	}

	private func launchApplication(path: String, bundleId: String?) {
		let workspace = NSWorkspace.shared
		let openConfig = NSWorkspace.OpenConfiguration()
		if !path.isEmpty {
			let appURL = URL(fileURLWithPath: path)
			workspace.openApplication(at: appURL, configuration: openConfig) { _, error in
				guard error != nil, let bundleId, !bundleId.isEmpty else { return }
				Task { @MainActor in
					let shared = NSWorkspace.shared
					if let fallbackURL = shared.urlForApplication(withBundleIdentifier: bundleId) {
						shared.openApplication(at: fallbackURL, configuration: NSWorkspace.OpenConfiguration())
					}
				}
			}
			return
		}
		if let bundleId, !bundleId.isEmpty,
			let appURL = workspace.urlForApplication(withBundleIdentifier: bundleId)
		{
			workspace.openApplication(at: appURL, configuration: openConfig)
		}
	}

	private func startAppDirectoryWatching() {
		guard appDirectoryWatcher == nil else { return }
		let observer = AppDirectoryChangeBridge { [weak self] changedAppPaths, fullRescan in
			DispatchQueue.main.async {
				MainActor.assumeIsolated {
					guard let self else { return }
					if fullRescan {
						IconCache.shared.invalidateAllApps()
					} else {
						IconCache.shared.invalidateApps(paths: changedAppPaths)
					}
					self.refreshApps()
				}
			}
		}
		do {
			appDirectoryWatcher = try AppDirectoryWatcher.start(observer: observer)
		} catch {
			Self.logger.error(
				"Failed to start app directory watcher: \(error.localizedDescription, privacy: .public)"
			)
		}
	}

	private func refreshApps() {
		refreshAppsTask?.cancel()
		refreshAppsTask = Task { @MainActor [weak self] in
			let items = await Task.detached(priority: .utility) {
				platformDiscoverApps()
			}.value
			guard !Task.isCancelled else { return }
			self?.dispatch(.appsUpdated(items: items, nowSecs: Self.nowSecs()))
		}
	}

	private func refreshSystemSettings() {
		refreshSystemSettingsTask?.cancel()
		refreshSystemSettingsTask = Task { @MainActor [weak self] in
			let items = await Task.detached(priority: .utility) {
				platformDiscoverSystemSettings()
			}.value
			guard !Task.isCancelled else { return }
			self?.dispatch(.systemSettingsUpdated(items: items, nowSecs: Self.nowSecs()))
		}
	}

	private func fetchExchangeRates() {
		guard exchangeRatesTask == nil else { return }
		let urlString = platformExchangeRatesUrl()

		exchangeRatesTask = Task { @MainActor [weak self] in
			defer { self?.exchangeRatesTask = nil }

			guard let url = URL(string: urlString) else {
				self?.dispatch(
					.exchangeRatesUpdated(
						rates: nil,
						error: "Invalid exchange-rate endpoint URL",
						nowSecs: Self.nowSecs()
					)
				)
				return
			}

			var request = URLRequest(url: url)
			request.timeoutInterval = 10
			request.cachePolicy = .reloadIgnoringLocalCacheData

			do {
				let (data, response) = try await URLSession.shared.data(for: request)
				if let http = response as? HTTPURLResponse, !(200..<300).contains(http.statusCode) {
					self?.dispatch(
						.exchangeRatesUpdated(
							rates: nil,
							error: "HTTP \(http.statusCode)",
							nowSecs: Self.nowSecs()
						)
					)
					return
				}
				guard let json = String(data: data, encoding: .utf8) else {
					self?.dispatch(
						.exchangeRatesUpdated(
							rates: nil,
							error: "Invalid UTF-8 exchange-rate response",
							nowSecs: Self.nowSecs()
						)
					)
					return
				}
				let fetchedAt = Self.nowSecs()
				let parsed = try await Task.detached(priority: .utility) {
					try platformParseAndCacheExchangeRates(json: json, fetchedAtSecs: fetchedAt)
				}.value
				self?.dispatch(
					.exchangeRatesUpdated(
						rates: parsed,
						error: nil,
						nowSecs: Self.nowSecs()
					)
				)
			} catch {
				self?.dispatch(
					.exchangeRatesUpdated(
						rates: nil,
						error: error.localizedDescription,
						nowSecs: Self.nowSecs()
					)
				)
			}
		}
	}

	private func presentPanel(generation: UInt64) {
		guard pendingShowGeneration == generation else { return }
		let freshWindows = pendingShowWindows
		let resolvedFocus = pendingShowFocus
		pendingShowGeneration = nil
		pendingShowWindows = nil
		pendingShowFocus = nil
		pendingShowTask?.cancel()
		pendingShowTask = nil

		let liveInputSource = platformCurrentInputSource()
		let currentInputSource: String?
		if let pending = pendingInputSourceRestore {
			pendingInputSourceRestore = nil
			if liveInputSource == pending.expectedCurrentSourceId {
				currentInputSource = pending.previousSourceId
			} else {
				currentInputSource = liveInputSource
			}
		} else {
			currentInputSource = liveInputSource
		}

		let now = Self.nowSecs()
		if case .some(let focusedWindowId) = resolvedFocus {
			recordWindowFocus(focusedWindowId)
		}
		if let freshWindows {
			dispatch(.windowsUpdated(items: freshWindows, nowSecs: now))
		} else {
			syncWindowsFromFastSnapshot(includeFocus: resolvedFocus == nil, now: now)
		}
		dispatch(
			.panelShown(
				nowSecs: now,
				currentInputSource: currentInputSource
			)
		)
		onPanelVisibilityChange?(true)
	}

	private func syncWindowsFromFastSnapshot(includeFocus: Bool, now: UInt64) {
		let frontmostApp = NSWorkspace.shared.frontmostApplication
		let frontmostPid = frontmostApp?.processIdentifier
		let ownPid = ProcessInfo.processInfo.processIdentifier
		let frontmostIsFinder = frontmostApp?.bundleIdentifier == "com.apple.finder"
		let selfWindows = openSelfWindowsSnapshot()
		let focusedSelfWindowId = (frontmostPid == ownPid) ? focusedSelfWindowIdProvider?() : nil

		if let snapshot = platformQuickWindowSnapshot(
			frontmostPid: frontmostPid.flatMap { $0 > 0 ? UInt32($0) : nil },
			frontmostIsFinder: frontmostIsFinder,
			trackedFocusedWindowId: session.focusedWindowId(),
			uncachedMruWindowIds: session.uncachedMruWindowIds(),
			selfWindows: selfWindows,
			focusedSelfWindowId: focusedSelfWindowId
		) {
			let focusUpdate: WindowFocusUpdate = includeFocus ? snapshot.focusUpdate : .unchanged
			dispatch(
				.windowsSynced(
					liveWindowIds: snapshot.liveWindowIds,
					candidateWindows: snapshot.candidateWindows,
					focusUpdate: focusUpdate,
					activeSpaceIds: snapshot.activeSpaceIds,
					nowSecs: now
				)
			)
		} else if let liveIds = liveWindowIdsIncludingSelf() {
			dispatch(.windowsPruned(liveWindowIds: liveIds, nowSecs: now))
		}
	}

	/// Synchronizes focus MRU and (optionally) the cached window list when an
	/// Ashley-owned standard window such as Settings opens, focuses, minimizes,
	/// deminiaturizes, or closes.
	func handleSelfWindowStateChanged(refreshList: Bool) {
		windowFocusTracker?.refreshSelfWindowFocus()
		if refreshList {
			if let liveIds = liveWindowIdsIncludingSelf() {
				dispatch(.windowsPruned(liveWindowIds: liveIds, nowSecs: Self.nowSecs()))
			}
			refreshWindows()
		}
	}

	/// Re-attaches focus tracking and refreshes the open-window catalog after
	/// system sleep/wake or screen unlock, when macOS may drop observers or
	/// reconfigure display Spaces.
	func handleSystemWakeOrUnlock() {
		windowFocusTracker?.reattachIfNeeded()
		refreshWindows()
	}

	private func openSelfWindowsSnapshot() -> [SelfWindow] {
		openSelfWindowsProvider?() ?? []
	}

	private func liveWindowIdsIncludingSelf() -> [UInt64]? {
		guard var liveIds = platformLiveWindowIds() else { return nil }
		for window in openSelfWindowsSnapshot() where window.windowId != 0 {
			liveIds.append(window.windowId)
		}
		return liveIds
	}

	private func startWindowFocusTracking() {
		guard windowFocusTracker == nil else { return }
		let tracker = WindowFocusTracker(
			focusedSelfWindowId: { [weak self] in
				self?.focusedSelfWindowIdProvider?()
			},
			onFocusedWindowChange: { [weak self] windowId in
				self?.recordWindowFocus(windowId)
			},
			onSpaceChange: { [weak self] in
				self?.handleActiveSpaceChanged()
			}
		)
		windowFocusTracker = tracker
		tracker.start()
	}

	private func handleActiveSpaceChanged() {
		guard pendingShowGeneration == nil, !quickSwitcherActive else { return }
		refreshWindows()
	}

	private func recordWindowFocus(_ windowId: UInt64?) {
		if viewState.visible {
			dispatch(.windowFocusChanged(windowId: windowId))
		} else {
			session.recordWindowFocus(windowId: windowId)
		}
	}

	private func refreshWindows() {
		windowRefreshGeneration &+= 1
		let generation = windowRefreshGeneration
		let selfWindows = openSelfWindowsSnapshot()
		refreshWindowsTask?.cancel()
		refreshWindowsTask = Task { @MainActor [weak self] in
			let items = await Task.detached(priority: .userInitiated) {
				platformEnumerateWindows(selfWindows: selfWindows)
			}.value
			guard let self, !Task.isCancelled, self.windowRefreshGeneration == generation else {
				return
			}
			self.dispatch(.windowsUpdated(items: items, nowSecs: Self.nowSecs()))
		}
	}

	private func refreshDisks() {
		IconCache.shared.invalidateVolumes()
		refreshDisksTask?.cancel()
		refreshDisksTask = Task { @MainActor [weak self] in
			let items = await Task.detached(priority: .userInitiated) {
				platformEnumerateEjectableDisks()
			}.value
			guard !Task.isCancelled else { return }
			self?.dispatch(.disksUpdated(items: items, nowSecs: Self.nowSecs()))
		}
	}

	private func installVolumeObservers() {
		guard workspaceVolumeObservers.isEmpty else { return }
		let center = NSWorkspace.shared.notificationCenter
		let names: [NSNotification.Name] = [
			NSWorkspace.didMountNotification,
			NSWorkspace.didUnmountNotification,
			NSWorkspace.didRenameVolumeNotification,
		]
		for name in names {
			let observer = center.addObserver(forName: name, object: nil, queue: .main) {
				[weak self] _ in
				MainActor.assumeIsolated {
					self?.refreshDisks()
				}
			}
			workspaceVolumeObservers.append(observer)
		}
	}

	private func revealQuickSwitcherPanelIfNeeded() {
		guard quickSwitcherActive, !quickSwitcherPanelShown, viewState.visible else { return }
		quickSwitcherShowTask?.cancel()
		quickSwitcherShowTask = nil
		quickSwitcherPanelShown = true
		onPanelVisibilityChange?(true)
	}

	private func endQuickSwitcherState(notifyInterceptor: Bool) {
		let wasActive = quickSwitcherActive
		quickSwitcherActive = false
		quickSwitcherPanelShown = false
		quickSwitcherShowTask?.cancel()
		quickSwitcherShowTask = nil
		if notifyInterceptor && wasActive {
			onQuickSwitcherSessionEnded?()
		}
	}

	private func cancelPendingShow() {
		pendingShowTask?.cancel()
		pendingShowTask = nil
		pendingShowGeneration = nil
		pendingShowWindows = nil
		pendingShowFocus = nil
		refreshFocusTask?.cancel()
		refreshFocusTask = nil
	}

	private func cancelWindowRefreshAndPendingShow() {
		cancelPendingShow()
		refreshWindowsTask?.cancel()
		refreshWindowsTask = nil
		windowRefreshGeneration &+= 1
	}

	private func cancelAsyncQueries() {
		fileSearchTask?.cancel()
		fileSearchTask = nil
		dictionaryWorker.cancelPending()
	}
}
