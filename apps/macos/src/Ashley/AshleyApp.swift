import AppKit
import AshleyBridge

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
	private let controller = LauncherController()
	private var panel: LauncherPanel?
	private var hotKeyManager: HotKeyManager?
	private var statusBarController: StatusBarController?
	private var settingsWindowController: SettingsWindowController?

	func applicationDidFinishLaunching(_ notification: Notification) {
		NSApp.setActivationPolicy(.accessory)

		let panel = LauncherPanel(controller: controller)
		panel.delegate = self
		self.panel = panel

		controller.onPanelVisibilityChange = { [weak self] visible in
			guard let self, let panel = self.panel else { return }
			if visible {
				panel.applyWindowTier(
					self.controller.viewState.windowTier,
					hasDetailPane: self.controller.viewState.detailPane != nil
				)
				panel.showOnCursorScreen()
			} else {
				panel.orderOut(nil)
			}
		}

		controller.onWindowTierChange = { [weak self] tier, hasDetailPane in
			self?.panel?.applyWindowTier(tier, hasDetailPane: hasDetailPane)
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
		hotKeyManager?.unregister()
		panel?.teardown()
		destroySettingsWindow()
	}

	func windowDidResignKey(_ notification: Notification) {
		if let resigned = notification.object as? LauncherPanel, resigned === panel {
			if controller.viewState.visible && !controller.viewState.settingsOpen {
				controller.hidePanel()
			}
		}
	}

	private func openSettingsWindow() {
		if let existing = settingsWindowController {
			existing.showAndActivate()
			return
		}
		let windowController = SettingsWindowController(controller: controller) { [weak self] in
			guard let self else { return }
			self.settingsWindowController = nil
			if self.controller.viewState.settingsOpen {
				self.controller.dispatch(.closeSettings)
			}
		}
		self.settingsWindowController = windowController
		windowController.showAndActivate()
	}

	private func destroySettingsWindow() {
		guard let existing = settingsWindowController else { return }
		settingsWindowController = nil
		existing.close()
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
