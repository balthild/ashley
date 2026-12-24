import AppKit
import AshleyBridge

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuItemValidation {
	private let controller = LauncherController()
	private var panel: LauncherPanel?
	private var hotKeyManager: HotKeyManager?
	private var statusBarController: StatusBarController?
	private var settingsWindowController: SettingsWindowController?
	private var globalClickMonitor: Any?
	private var localClickMonitor: Any?
	private var workspaceActivationObserver: NSObjectProtocol?

	func applicationDidFinishLaunching(_ notification: Notification) {
		NSApp.setActivationPolicy(.accessory)
		installMainMenu()

		let panel = LauncherPanel(controller: controller)
		panel.delegate = self
		panel.actionMenuPanel.delegate = self
		self.panel = panel

		controller.onPanelVisibilityChange = { [weak self] visible in
			guard let self, let panel = self.panel else { return }
			if visible {
				panel.applyLayout(
					for: self.controller.viewState,
					config: self.controller.config
				)
				panel.showOnCursorScreen()
				self.startOutsideDismissMonitoring()
			} else {
				self.stopOutsideDismissMonitoring()
				panel.hidePanel()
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

		controller.onSettingsVisibilityChange = { [weak self] open in
			guard let self else { return }
			if open {
				self.openSettingsWindow()
			} else {
				self.destroySettingsWindow()
			}
		}

		let manager = HotKeyManager { [weak self] in
			self?.controller.togglePanel()
		}
		_ = manager.register(spec: controller.config.hotkey)
		self.hotKeyManager = manager
		self.statusBarController = StatusBarController(controller: controller)

		controller.bootstrapIndex()
		controller.showPanel()
	}

	func applicationWillTerminate(_ notification: Notification) {
		stopOutsideDismissMonitoring()
		controller.stopMonitoring()
		if controller.viewState.visible {
			controller.hidePanel()
		}
		hotKeyManager?.unregister()
		panel?.teardown()
		destroySettingsWindow()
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
		guard resigned === panel || resigned === panel.actionMenuPanel else { return }

		// Defer one runloop turn so key-window handoffs between `LauncherPanel` and
		// its child `ActionMenuPanel` settle before checking key state.
		DispatchQueue.main.async { [weak self] in
			guard let self, let panel = self.panel else { return }
			if panel.actionMenuPanel.isKeyWindow {
				return
			}
			if panel.isKeyWindow {
				if self.controller.viewState.actionMenu.open {
					self.controller.dispatch(.cancel)
				}
				return
			}
			if self.controller.viewState.visible {
				self.controller.hidePanel()
			}
		}
	}

	private func startOutsideDismissMonitoring() {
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
	}

	private func handleGlobalMouseDown() {
		guard controller.viewState.visible, let panel else { return }

		// Clicking a CJK IME candidate bar (owned by an external input-method process)
		// arrives as a global mouse-down while the active field editor still has marked text.
		if hasActiveIMEComposition(in: panel),
			isExternalFloatingOverlay(at: NSEvent.mouseLocation)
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
					actionMenuWasOpen: controller.viewState.actionMenu.open
				)
			}
			return
		}
		if targetWindow === panel.actionMenuPanel {
			return
		}
		// Keep the panel open when clicking Ashley's menu bar icon so its Toggle item works.
		if targetWindow === statusBarController?.statusWindow {
			return
		}
		// Preserve native right-click context menus and popups opened from the launcher.
		if targetWindow.parent === panel
			|| targetWindow.parent === panel.actionMenuPanel
			|| targetWindow.level.rawValue >= NSWindow.Level.popUpMenu.rawValue
		{
			return
		}

		controller.hidePanel()
	}

	private func handleWorkspaceApplicationActivated(pid: pid_t?) {
		guard controller.viewState.visible else { return }
		if pid == ProcessInfo.processInfo.processIdentifier {
			return
		}
		controller.hidePanel()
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
	private func isExternalFloatingOverlay(at cocoaPoint: NSPoint) -> Bool {
		let primaryHeight = CGDisplayBounds(CGMainDisplayID()).height
		let cgPoint = CGPoint(x: cocoaPoint.x, y: primaryHeight - cocoaPoint.y)

		guard
			let list = CGWindowListCopyWindowInfo(
				[.optionOnScreenOnly, .excludeDesktopElements],
				kCGNullWindowID
			) as? [[String: Any]]
		else {
			return false
		}

		let selfPID = ProcessInfo.processInfo.processIdentifier
		for info in list {
			if let ownerPID = info[kCGWindowOwnerPID as String] as? pid_t, ownerPID == selfPID {
				continue
			}
			if let alpha = info[kCGWindowAlpha as String] as? Double, alpha <= 0 {
				continue
			}
			guard
				let boundsDict = info[kCGWindowBounds as String] as? NSDictionary,
				let bounds = CGRect(dictionaryRepresentation: boundsDict),
				!bounds.isEmpty,
				bounds.contains(cgPoint)
			else {
				continue
			}
			let layer = (info[kCGWindowLayer as String] as? Int) ?? 0
			return layer > 0
		}
		return false
	}

	func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
		switch menuItem.action {
		case #selector(handleQuitMenuItem), #selector(handleHideMenuItem):
			// Keep Cmd+Q / Cmd+H active for the Settings window while preventing accidental
			// dismissal or termination when only the floating launcher panels are focused.
			let keyWindow = NSApp.keyWindow
			return settingsWindowController != nil && keyWindow !== panel
				&& keyWindow !== panel?.actionMenuPanel
		default:
			return true
		}
	}

	private func openSettingsWindow() {
		controller.refreshInputSources()
		if let existing = settingsWindowController {
			updateActivationPolicy()
			existing.showAndActivate()
			return
		}
		let windowController = SettingsWindowController(controller: controller) { [weak self] in
			guard let self else { return }
			self.settingsWindowController = nil
			if self.controller.viewState.settingsOpen {
				self.controller.dispatch(.closeSettings)
			}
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
		if switchedPolicy {
			// WindowServer applies `.accessory` -> `.regular` asynchronously, so re-activating
			// on the next runloop turn brings the Settings window to the front reliably.
			DispatchQueue.main.async { [weak self] in
				self?.settingsWindowController?.showAndActivate()
			}
		}
	}

	private func destroySettingsWindow() {
		guard let existing = settingsWindowController else { return }
		settingsWindowController = nil
		existing.close()
		DispatchQueue.main.async { [weak self] in
			self?.updateActivationPolicy()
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
		let quitItem = NSMenuItem(
			title: "Quit Ashley",
			action: #selector(handleQuitMenuItem),
			keyEquivalent: "q"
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
