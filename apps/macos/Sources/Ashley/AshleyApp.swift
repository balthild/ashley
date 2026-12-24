import AppKit
import AshleyBridge

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSMenuItemValidation {
	private let controller = LauncherController()
	private var panel: LauncherPanel?
	private var hotKeyManager: HotKeyManager?
	private var statusBarController: StatusBarController?
	private var settingsWindowController: SettingsWindowController?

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
			} else {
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
		// its child `ActionMenuPanel` settle before checking `NSApp.keyWindow`.
		DispatchQueue.main.async { [weak self] in
			guard let self, let panel = self.panel else { return }
			let keyWindow = NSApp.keyWindow
			if keyWindow === panel.actionMenuPanel {
				return
			}
			if keyWindow === panel {
				if self.controller.viewState.actionMenu.open {
					self.controller.dispatch(.cancel)
				}
				return
			}
			if self.controller.viewState.visible && !self.controller.viewState.settingsOpen {
				self.controller.hidePanel()
			}
		}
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
