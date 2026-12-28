import AppKit
import AshleyBridge

/// Minimal macOS menu bar extra (`NSStatusItem`) providing quick access
/// to toggle Ashley, rescan apps/windows, open Settings, or quit when
/// running as an `LSUIElement` accessory app.
@MainActor
final class StatusBarController: NSObject {
	private let statusItem: NSStatusItem
	private let controller: LauncherController
	private let toggleMenuItem: NSMenuItem

	init(controller: LauncherController) {
		self.controller = controller
		self.statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
		self.toggleMenuItem = NSMenuItem(
			title: "Toggle Ashley",
			action: #selector(handleToggle),
			keyEquivalent: ""
		)

		super.init()

		if let button = statusItem.button {
			button.image = Self.makeStatusBarImage()
			button.toolTip = "Ashley"
		}

		let menu = NSMenu()
		toggleMenuItem.target = self
		menu.addItem(toggleMenuItem)

		menu.addItem(.separator())

		let refreshItem = NSMenuItem(
			title: "Refresh Index",
			action: #selector(handleRefresh),
			keyEquivalent: ""
		)
		refreshItem.target = self
		menu.addItem(refreshItem)

		let settingsItem = NSMenuItem(
			title: "Settings…",
			action: #selector(handleSettings),
			keyEquivalent: ","
		)
		settingsItem.target = self
		menu.addItem(settingsItem)

		menu.addItem(.separator())

		let quitItem = NSMenuItem(
			title: "Quit Ashley",
			action: #selector(handleQuit),
			keyEquivalent: ""
		)
		quitItem.target = self
		menu.addItem(quitItem)

		statusItem.menu = menu
		updateHotkeyDisplay(controller.config.hotkey)
	}

	var statusWindow: NSWindow? {
		statusItem.button?.window
	}

	/// Removes the status item from the system status bar.
	func remove() {
		statusItem.menu = nil
		NSStatusBar.system.removeStatusItem(statusItem)
	}

	func updateHotkeyDisplay(_ hotkey: String) {
		if let chord = HotKeyChord.parse(hotkey), !chord.menuKeyEquivalent.isEmpty {
			toggleMenuItem.keyEquivalent = chord.menuKeyEquivalent
			toggleMenuItem.keyEquivalentModifierMask = chord.modifierFlags
		} else {
			toggleMenuItem.keyEquivalent = ""
			toggleMenuItem.keyEquivalentModifierMask = []
		}
	}

	@objc private func handleToggle() {
		controller.togglePanel()
	}

	@objc private func handleRefresh() {
		controller.bootstrapIndex()
	}

	@objc private func handleSettings() {
		controller.openSettings(group: nil)
	}

	@objc private func handleQuit() {
		NSApp.terminate(nil)
	}

	private static func makeStatusBarImage() -> NSImage? {
		if let url = Bundle.main.url(forResource: "StatusBarIcon", withExtension: "pdf"),
			let image = NSImage(contentsOf: url)
		{
			image.isTemplate = true
			image.accessibilityDescription = "Ashley"
			return image
		}
		let fallback = NSImage(systemSymbolName: "magnifyingglass", accessibilityDescription: "Ashley")
		fallback?.isTemplate = true
		return fallback
	}
}
