import AppKit
import AshleyBridge

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuItemValidation {
	private let controller = LauncherController()
	private var panel: LauncherPanel?
	private var hotKeyManager: HotKeyManager?
	private var cmdTabInterceptor: CmdTabInterceptor?
	private var statusBarController: StatusBarController?
	private var settingsWindowController: SettingsWindowController?
	private var globalClickMonitor: Any?
	private var localClickMonitor: Any?
	private var workspaceActivationObserver: NSObjectProtocol?
	private var workspaceSpaceObserver: NSObjectProtocol?
	private var outsideMonitoringGeneration: UInt64 = 0

	func applicationDidFinishLaunching(_ notification: Notification) {
		NSApp.setActivationPolicy(.accessory)
		installMainMenu()

		let panel = LauncherPanel(controller: controller)
		panel.delegate = self
		panel.actionMenuPanel.delegate = self
		panel.footerMenuPanel.delegate = self
		self.panel = panel

		controller.isPanelOnActiveSpace = { [weak self] in
			self?.panel?.isOnActiveSpace ?? false
		}

		controller.isPanelHideTeardownPending = { [weak self] in
			self?.panel?.isHideTeardownPending ?? false
		}

		controller.onPanelVisibilityChange = { [weak self] visible in
			guard let self, let panel = self.panel else { return }
			self.outsideMonitoringGeneration &+= 1
			let generation = self.outsideMonitoringGeneration
			if visible {
				panel.showOnCursorScreen(
					for: self.controller.viewState,
					config: self.controller.config
				)
				// Defer global monitor registration off the initial presentation frame so
				// HIToolbox `SyncEventMonitorMask` IPC does not stall `showOnCursorScreen`.
				DispatchQueue.main.async { [weak self] in
					guard let self,
						self.outsideMonitoringGeneration == generation,
						self.controller.viewState.visible
					else {
						return
					}
					self.startOutsideDismissMonitoring()
				}
			} else {
				panel.hidePanel { [weak self] in
					self?.controller.completePanelHideTeardown()
				}
				// Defer global monitor teardown by one runloop turn alongside `hidePanel`'s
				// deferred editor cleanup so `orderOut(nil)` commits immediately.
				DispatchQueue.main.async { [weak self] in
					guard let self,
						self.outsideMonitoringGeneration == generation,
						!self.controller.viewState.visible
					else {
						return
					}
					self.stopOutsideDismissMonitoring()
				}
			}
		}

		controller.onPanelLayoutChange = { [weak self] viewState, config in
			self?.panel?.applyLayout(for: viewState, config: config)
		}

		controller.onMeasuredListHeightChange = { [weak self] height, key in
			self?.panel?.updateMeasuredListHeight(height, for: key)
		}

		controller.onHotkeyChange = { [weak self] newHotkey in
			_ = self?.hotKeyManager?.register(spec: newHotkey)
			self?.statusBarController?.updateHotkeyDisplay(newHotkey)
		}

		controller.onReplaceWindowSwitcherChange = { [weak self] enabled in
			guard let self else { return }
			let started = self.cmdTabInterceptor?.setEnabled(enabled) ?? false
			if enabled && !started && !platformIsAccessibilityTrusted() {
				self.controller.requestAccessibilityPermission()
			}
		}

		controller.onShowStatusBarIconChange = { [weak self] visible in
			self?.updateStatusBarVisibility(visible)
		}

		controller.onQuickSwitcherSessionEnded = { [weak self] in
			self?.cmdTabInterceptor?.endSession()
		}

		controller.onAccessibilityTrustedChanged = { [weak self] trusted in
			if trusted {
				self?.cmdTabInterceptor?.refreshIfEnabled()
			}
		}

		controller.onFooterMenuVisibilityChange = { [weak self] open in
			self?.panel?.syncFooterMenu(open: open)
		}

		controller.onSettingsOpen = { [weak self] group in
			self?.openSettingsWindow(selecting: group)
		}

		controller.onSettingsClose = { [weak self] in
			self?.destroySettingsWindow()
		}

		controller.openSelfWindowsProvider = { [weak self] in
			self?.openSelfWindows() ?? []
		}

		controller.focusedSelfWindowIdProvider = { [weak self] in
			self?.focusedSelfWindowId()
		}

		controller.onFocusSelfWindow = { [weak self] windowId in
			self?.focusSelfWindow(windowId: windowId) ?? false
		}

		#if DEBUG
			controller.onRestartToRelease = { [weak self] targetURL in
				self?.restartToRelease(at: targetURL)
			}
		#endif

		let manager = HotKeyManager { [weak self] in
			self?.controller.togglePanel()
		}
		_ = manager.register(spec: controller.config.hotkey)
		self.hotKeyManager = manager

		let interceptor = CmdTabInterceptor(
			onStep: { [weak self] delta in
				self?.controller.stepQuickWindowSwitcher(delta: delta)
			},
			onConfirm: { [weak self] in
				self?.controller.confirmQuickWindowSwitcher()
			},
			onCancel: { [weak self] in
				self?.controller.cancelQuickWindowSwitcher()
			},
			onSystemWakeOrUnlock: { [weak self] in
				self?.controller.handleSystemWakeOrUnlock()
			}
		)
		self.cmdTabInterceptor = interceptor
		_ = interceptor.setEnabled(controller.config.replaceSystemWindowSwitcher)

		updateStatusBarVisibility(controller.config.showStatusBarIcon)

		controller.bootstrapIndex()
		controller.showPanel()
	}

	func applicationWillTerminate(_ notification: Notification) {
		outsideMonitoringGeneration &+= 1
		stopOutsideDismissMonitoring()
		controller.stopMonitoring()
		if controller.viewState.visible {
			controller.hidePanel()
		}
		hotKeyManager?.unregister()
		cmdTabInterceptor?.stop()
		updateStatusBarVisibility(false)
		panel?.teardown()
		controller.completePanelHideTeardown()
		destroySettingsWindow(refreshWindows: false)
	}

	func windowWillReturnFieldEditor(_ sender: NSWindow, to client: Any?) -> Any? {
		if let launcherPanel = sender as? LauncherPanel {
			return launcherPanel.fieldEditor(for: client)
		}
		if let actionPanel = sender as? ActionMenuPanel {
			return actionPanel.fieldEditor(for: client)
		}
		return nil
	}

	func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool
	{
		if let existing = settingsWindowController {
			existing.showAndActivate()
		}
		return true
	}

	func windowDidResignKey(_ notification: Notification) {
		guard let panel else { return }
		let resigned = notification.object as? NSWindow
		guard
			resigned === panel || resigned === panel.actionMenuPanel
				|| resigned === panel.footerMenuPanel
		else {
			return
		}

		// Defer one runloop turn so key-window handoffs between `LauncherPanel` and
		// its child menu panels settle before checking key state.
		DispatchQueue.main.async { [weak self] in
			guard let self, let panel = self.panel else { return }
			if panel.actionMenuPanel.isKeyWindow || panel.footerMenuPanel.isKeyWindow {
				return
			}
			if panel.isKeyWindow {
				if self.controller.viewState.actionMenu.open {
					self.controller.dispatch(.cancel)
				}
				if self.controller.footerMenuOpen {
					self.controller.closeFooterMenu()
				}
				return
			}
			if self.controller.viewState.visible {
				self.controller.hidePanel()
			}
		}
	}

	private func startOutsideDismissMonitoring() {
		if globalClickMonitor != nil,
			localClickMonitor != nil,
			workspaceActivationObserver != nil,
			workspaceSpaceObserver != nil
		{
			return
		}
		stopOutsideDismissMonitoring()

		// `.nonactivatingPanel` in an inactive `.accessory` app does not reliably receive
		// `windowDidResignKey` when clicking into another app (especially the already-frontmost
		// app or Desktop), so monitor outside clicks and app activations while visible.
		let clickMask: NSEvent.EventTypeMask = [.leftMouseDown, .rightMouseDown, .otherMouseDown]
		globalClickMonitor = NSEvent.addGlobalMonitorForEvents(matching: clickMask) {
			[weak self] _ in
			MainActor.assumeIsolated {
				self?.handleGlobalMouseDown()
			}
		}
		let localMask: NSEvent.EventTypeMask = [clickMask, .leftMouseUp]
		localClickMonitor = NSEvent.addLocalMonitorForEvents(matching: localMask) {
			[weak self] event in
			self?.handleLocalMouseEvent(event)
			return event
		}
		workspaceActivationObserver = NSWorkspace.shared.notificationCenter.addObserver(
			forName: NSWorkspace.didActivateApplicationNotification,
			object: nil,
			queue: .main
		) { [weak self] notification in
			let activatedPID =
				(notification.userInfo?[NSWorkspace.applicationUserInfoKey]
				as? NSRunningApplication)?
				.processIdentifier
			MainActor.assumeIsolated {
				self?.handleWorkspaceApplicationActivated(pid: activatedPID)
			}
		}
		workspaceSpaceObserver = NSWorkspace.shared.notificationCenter.addObserver(
			forName: NSWorkspace.activeSpaceDidChangeNotification,
			object: nil,
			queue: .main
		) { [weak self] _ in
			MainActor.assumeIsolated {
				self?.handleWorkspaceSpaceChanged()
			}
		}
	}

	private func stopOutsideDismissMonitoring() {
		if let monitor = globalClickMonitor {
			NSEvent.removeMonitor(monitor)
			globalClickMonitor = nil
		}
		if let monitor = localClickMonitor {
			NSEvent.removeMonitor(monitor)
			localClickMonitor = nil
		}
		if let observer = workspaceActivationObserver {
			NSWorkspace.shared.notificationCenter.removeObserver(observer)
			workspaceActivationObserver = nil
		}
		if let observer = workspaceSpaceObserver {
			NSWorkspace.shared.notificationCenter.removeObserver(observer)
			workspaceSpaceObserver = nil
		}
	}

	private func handleGlobalMouseDown() {
		guard controller.viewState.visible, let panel else { return }

		let mouseLocation = NSEvent.mouseLocation
		let hitWindowNumber = NSWindow.windowNumber(
			at: mouseLocation,
			belowWindowWithWindowNumber: 0
		)
		// WindowServer intercepts mouse-downs in the hidden `.titled` titlebar region
		// (for example, server-side window drags) and can surface them through the global
		// monitor even when the click hits Ashley's own panel or status bar item.
		if hitWindowNumber > 0,
			let hitWindow = NSApp.window(withWindowNumber: hitWindowNumber),
			shouldKeepPanelOpen(for: hitWindow, panel: panel)
		{
			return
		}

		// Clicking a CJK IME candidate bar (owned by an external input-method process)
		// arrives as a global mouse-down while the active field editor still has marked text.
		if hasActiveIMEComposition(in: panel),
			isExternalFloatingOverlay(at: mouseLocation)
		{
			return
		}

		controller.hidePanel()
	}

	private func handleLocalMouseEvent(_ event: NSEvent) {
		if event.type == .leftMouseUp {
			DispatchQueue.main.async { [weak self] in
				self?.controller.clearMainPanelMouseDownState()
			}
			return
		}
		handleLocalMouseDown(event)
	}

	private func handleLocalMouseDown(_ event: NSEvent) {
		guard controller.viewState.visible, let panel else { return }
		guard let targetWindow = event.window else { return }

		if targetWindow === panel {
			if event.type == .leftMouseDown {
				controller.noteMainPanelMouseDown(
					actionMenuWasOpen: controller.viewState.actionMenu.open,
					footerMenuWasOpen: controller.footerMenuOpen
				)
			}
			return
		}
		if shouldKeepPanelOpen(for: targetWindow, panel: panel) {
			return
		}

		controller.hidePanel()
	}

	private func shouldKeepPanelOpen(for targetWindow: NSWindow, panel: LauncherPanel) -> Bool {
		if targetWindow === panel || targetWindow === panel.actionMenuPanel
			|| targetWindow === panel.footerMenuPanel
		{
			return true
		}
		// Keep the panel open when clicking Ashley's menu bar icon so its Toggle item works.
		if targetWindow === statusBarController?.statusWindow {
			return true
		}
		// Preserve native right-click context menus and popups opened from the launcher.
		if targetWindow.parent === panel
			|| targetWindow.parent === panel.actionMenuPanel
			|| targetWindow.parent === panel.footerMenuPanel
			|| targetWindow.level.rawValue >= NSWindow.Level.popUpMenu.rawValue
		{
			return true
		}
		return false
	}

	private func handleWorkspaceApplicationActivated(pid: pid_t?) {
		guard controller.viewState.visible else { return }
		if pid == ProcessInfo.processInfo.processIdentifier {
			return
		}
		controller.hidePanel()
	}

	private func handleWorkspaceSpaceChanged() {
		guard controller.viewState.visible, let panel else { return }
		// Only dismiss when the panel is actually off the active Space so a delayed
		// notification (~1 s after transition) never hides a panel freshly re-summoned
		// onto the destination Space.
		if !panel.isOnActiveSpace {
			controller.hidePanel()
		}
	}

	private func hasActiveIMEComposition(in panel: LauncherPanel) -> Bool {
		if let editor = panel.firstResponder as? NSTextView, editor.hasMarkedText() {
			return true
		}
		if let editor = panel.actionMenuPanel.firstResponder as? NSTextView,
			editor.hasMarkedText()
		{
			return true
		}
		return false
	}

	/// Returns whether the topmost external on-screen window under `cocoaPoint`
	/// sits above normal desktop layer `0` (for example, an IME candidate popup).
	///
	/// Reads CoreFoundation collections directly instead of bridging to Swift
	/// dictionaries or calling `CGRect(dictionaryRepresentation:)`, which throws an
	/// Objective-C exception if a bounds field has an unexpected value type.
	private func isExternalFloatingOverlay(at cocoaPoint: NSPoint) -> Bool {
		let primaryHeight = CGDisplayBounds(CGMainDisplayID()).height
		let cgPoint = CGPoint(x: cocoaPoint.x, y: primaryHeight - cocoaPoint.y)

		guard
			let list = CGWindowListCopyWindowInfo(
				[.optionOnScreenOnly, .excludeDesktopElements],
				kCGNullWindowID
			)
		else {
			return false
		}

		let selfPID = Int64(ProcessInfo.processInfo.processIdentifier)
		let count = CFArrayGetCount(list)
		for index in 0..<count {
			guard let rawEntry = CFArrayGetValueAtIndex(list, index) else { continue }
			let entry = Unmanaged<CFTypeRef>.fromOpaque(rawEntry).takeUnretainedValue()
			guard CFGetTypeID(entry) == CFDictionaryGetTypeID() else { continue }
			let dict = unsafeDowncast(entry, to: CFDictionary.self)

			if let ownerPID = Self.cfDictInt64(dict, key: kCGWindowOwnerPID), ownerPID == selfPID {
				continue
			}
			if let alpha = Self.cfDictDouble(dict, key: kCGWindowAlpha), alpha <= 0 {
				continue
			}
			guard let bounds = Self.cfDictBounds(dict), !bounds.isEmpty, bounds.contains(cgPoint) else {
				continue
			}
			let layer = Self.cfDictInt64(dict, key: kCGWindowLayer) ?? 0
			return layer > 0
		}
		return false
	}

	private static let boundsKeyX: CFString = "X" as CFString
	private static let boundsKeyY: CFString = "Y" as CFString
	private static let boundsKeyWidth: CFString = "Width" as CFString
	private static let boundsKeyHeight: CFString = "Height" as CFString

	private static func cfDictInt64(_ dict: CFDictionary, key: CFString) -> Int64? {
		guard let raw = CFDictionaryGetValue(dict, Unmanaged.passUnretained(key).toOpaque()) else {
			return nil
		}
		let value = Unmanaged<CFTypeRef>.fromOpaque(raw).takeUnretainedValue()
		guard CFGetTypeID(value) == CFNumberGetTypeID() else { return nil }
		let number = unsafeDowncast(value, to: CFNumber.self)
		var out: Int64 = 0
		return CFNumberGetValue(number, .sInt64Type, &out) ? out : nil
	}

	private static func cfDictDouble(_ dict: CFDictionary, key: CFString) -> Double? {
		guard let raw = CFDictionaryGetValue(dict, Unmanaged.passUnretained(key).toOpaque()) else {
			return nil
		}
		let value = Unmanaged<CFTypeRef>.fromOpaque(raw).takeUnretainedValue()
		guard CFGetTypeID(value) == CFNumberGetTypeID() else { return nil }
		let number = unsafeDowncast(value, to: CFNumber.self)
		var out: Double = 0
		return CFNumberGetValue(number, .float64Type, &out) ? out : nil
	}

	private static func cfDictBounds(_ dict: CFDictionary) -> CGRect? {
		guard
			let raw = CFDictionaryGetValue(
				dict,
				Unmanaged.passUnretained(kCGWindowBounds).toOpaque()
			)
		else {
			return nil
		}
		let value = Unmanaged<CFTypeRef>.fromOpaque(raw).takeUnretainedValue()
		guard CFGetTypeID(value) == CFDictionaryGetTypeID() else { return nil }
		let boundsDict = unsafeDowncast(value, to: CFDictionary.self)
		guard
			let x = cfDictDouble(boundsDict, key: boundsKeyX),
			let y = cfDictDouble(boundsDict, key: boundsKeyY),
			let width = cfDictDouble(boundsDict, key: boundsKeyWidth),
			let height = cfDictDouble(boundsDict, key: boundsKeyHeight)
		else {
			return nil
		}
		return CGRect(x: x, y: y, width: width, height: height)
	}

	func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
		switch menuItem.action {
		case #selector(handleHideMenuItem):
			// Keep Cmd+H active for the Settings window while preventing accidental
			// hiding when only the floating launcher panels are focused.
			let keyWindow = NSApp.keyWindow
			return settingsWindowController != nil && keyWindow !== panel
				&& keyWindow !== panel?.actionMenuPanel && keyWindow !== panel?.footerMenuPanel
		default:
			return true
		}
	}

	private func openSelfWindows() -> [SelfWindow] {
		guard let window = settingsWindowController?.window, window.windowNumber > 0 else {
			return []
		}
		return [
			SelfWindow(
				windowId: UInt64(window.windowNumber),
				title: window.title
			)
		]
	}

	private func focusedSelfWindowId() -> UInt64? {
		guard let window = settingsWindowController?.window,
			window.windowNumber > 0,
			window.isVisible,
			!window.isMiniaturized,
			!NSApp.isHidden,
			window.isOnActiveSpace
		else {
			return nil
		}
		return UInt64(window.windowNumber)
	}

	private func focusSelfWindow(windowId: UInt64) -> Bool {
		guard let settings = settingsWindowController,
			let window = settings.window,
			window.windowNumber > 0,
			UInt64(window.windowNumber) == windowId
		else {
			return false
		}
		settings.showAndActivate()
		return true
	}

	private func openSettingsWindow(selecting group: String?) {
		controller.refreshInputSources()
		if let existing = settingsWindowController {
			existing.selectGroup(group)
			updateActivationPolicy()
			existing.showAndActivate()
			controller.handleSelfWindowStateChanged(refreshList: false)
			return
		}
		let windowController = SettingsWindowController(
			controller: controller,
			initialGroupID: group
		) { [weak self] in
			guard let self else { return }
			self.settingsWindowController = nil
			if self.controller.viewState.settingsOpen {
				self.controller.dispatch(.closeSettings)
			}
			self.controller.handleSelfWindowStateChanged(refreshList: true)
			// Defer returning to `.accessory` until after AppKit finishes ordering out
			// the closing window in `windowWillClose`.
			DispatchQueue.main.async { [weak self] in
				self?.updateActivationPolicy()
			}
		}
		self.settingsWindowController = windowController
		let switchedPolicy = NSApp.activationPolicy() != .regular
		updateActivationPolicy()
		windowController.showAndActivate()
		controller.handleSelfWindowStateChanged(refreshList: true)
		if switchedPolicy {
			// WindowServer applies `.accessory` -> `.regular` asynchronously, so re-activating
			// on the next runloop turn brings the Settings window to the front reliably.
			DispatchQueue.main.async { [weak self] in
				self?.settingsWindowController?.showAndActivate()
			}
		}
	}

	private func destroySettingsWindow(refreshWindows: Bool = true) {
		guard let existing = settingsWindowController else { return }
		settingsWindowController = nil
		existing.close()
		if refreshWindows {
			controller.handleSelfWindowStateChanged(refreshList: true)
		}
		DispatchQueue.main.async { [weak self] in
			self?.updateActivationPolicy()
		}
	}

	private func updateStatusBarVisibility(_ visible: Bool) {
		if visible {
			if statusBarController == nil {
				statusBarController = StatusBarController(controller: controller)
			}
		} else if let existing = statusBarController {
			existing.remove()
			statusBarController = nil
		}
	}

	private func updateActivationPolicy() {
		let target: NSApplication.ActivationPolicy =
			settingsWindowController == nil ? .accessory : .regular
		if NSApp.activationPolicy() != target {
			NSApp.setActivationPolicy(target)
		}
	}

	private func installMainMenu() {
		let mainMenu = NSMenu()

		let appMenuItem = NSMenuItem()
		let appMenu = NSMenu()
		let hideItem = NSMenuItem(
			title: "Hide Ashley",
			action: #selector(handleHideMenuItem),
			keyEquivalent: "h"
		)
		hideItem.target = self
		appMenu.addItem(hideItem)
		let hideOthersItem = NSMenuItem(
			title: "Hide Others",
			action: #selector(NSApplication.hideOtherApplications(_:)),
			keyEquivalent: "h"
		)
		hideOthersItem.keyEquivalentModifierMask = [.command, .option]
		appMenu.addItem(hideOthersItem)
		appMenu.addItem(
			NSMenuItem(
				title: "Show All",
				action: #selector(NSApplication.unhideAllApplications(_:)),
				keyEquivalent: ""
			)
		)
		appMenu.addItem(.separator())
		// Omit `Cmd+Q` so pressing it while Settings is open cannot accidentally quit
		// the background launcher. Users can still quit explicitly from the menu.
		let quitItem = NSMenuItem(
			title: "Quit Ashley",
			action: #selector(handleQuitMenuItem),
			keyEquivalent: ""
		)
		quitItem.target = self
		appMenu.addItem(quitItem)
		appMenuItem.submenu = appMenu
		mainMenu.addItem(appMenuItem)

		let fileMenuItem = NSMenuItem()
		let fileMenu = NSMenu(title: "File")
		fileMenu.addItem(
			NSMenuItem(
				title: "Close Window",
				action: #selector(NSWindow.performClose(_:)),
				keyEquivalent: "w"
			)
		)
		fileMenuItem.submenu = fileMenu
		mainMenu.addItem(fileMenuItem)

		let editMenuItem = NSMenuItem()
		let editMenu = NSMenu(title: "Edit")
		editMenu.addItem(NSMenuItem(title: "Undo", action: Selector(("undo:")), keyEquivalent: "z"))
		let redoItem = NSMenuItem(title: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
		redoItem.keyEquivalentModifierMask = [.command, .shift]
		editMenu.addItem(redoItem)
		editMenu.addItem(.separator())
		editMenu.addItem(
			NSMenuItem(title: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
		)
		editMenu.addItem(
			NSMenuItem(title: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
		)
		editMenu.addItem(
			NSMenuItem(title: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
		)
		editMenu.addItem(
			NSMenuItem(
				title: "Select All",
				action: #selector(NSText.selectAll(_:)),
				keyEquivalent: "a"
			)
		)
		editMenuItem.submenu = editMenu
		mainMenu.addItem(editMenuItem)

		let windowMenuItem = NSMenuItem()
		let windowMenu = NSMenu(title: "Window")
		windowMenu.addItem(
			NSMenuItem(
				title: "Minimize",
				action: #selector(NSWindow.performMiniaturize(_:)),
				keyEquivalent: "m"
			)
		)
		windowMenu.addItem(
			NSMenuItem(
				title: "Zoom",
				action: #selector(NSWindow.performZoom(_:)),
				keyEquivalent: ""
			)
		)
		windowMenu.addItem(.separator())
		windowMenu.addItem(
			NSMenuItem(
				title: "Bring All to Front",
				action: #selector(NSApplication.arrangeInFront(_:)),
				keyEquivalent: ""
			)
		)
		windowMenuItem.submenu = windowMenu
		mainMenu.addItem(windowMenuItem)

		NSApp.mainMenu = mainMenu
		NSApp.windowsMenu = windowMenu
	}

	@objc private func handleHideMenuItem() {
		NSApp.hide(nil)
	}

	@objc private func handleQuitMenuItem() {
		NSApp.terminate(nil)
	}

	#if DEBUG
		private func restartToRelease(at targetURL: URL) {
			controller.hidePanel()
			hotKeyManager?.unregister()

			let openConfig = NSWorkspace.OpenConfiguration()
			// Launch a separate instance because the installed Release bundle shares
			// `com.balthild.ashley` with the currently running Debug process.
			openConfig.createsNewApplicationInstance = true
			NSWorkspace.shared.openApplication(at: targetURL, configuration: openConfig) {
				[weak self] _, error in
				Task { @MainActor [weak self] in
					guard let self else { return }
					if error != nil {
						_ = self.hotKeyManager?.register(spec: self.controller.config.hotkey)
						NSSound.beep()
					} else {
						NSApp.terminate(nil)
					}
				}
			}
		}
	#endif
}

@main
@MainActor
enum AshleyMain {
	static func main() {
		let app = NSApplication.shared
		let delegate = AppDelegate()
		app.delegate = delegate
		withExtendedLifetime(delegate) {
			app.run()
		}
	}
}
