import AppKit
import AshleyBridge

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
	private var panel: LauncherPanel?
	private var hotKeyManager: HotKeyManager?
	private let session = LauncherSession()

	func applicationDidFinishLaunching(_ notification: Notification) {
		NSApp.setActivationPolicy(.accessory)

		let panel = LauncherPanel(contentRect: NSRect(x: 0, y: 0, width: 680, height: 60))
		panel.showOnCursorScreen()
		self.panel = panel

		let manager = HotKeyManager { [weak self] in
			self?.panel?.toggleVisibility()
		}
		_ = manager.register(spec: session.config().hotkey)
		self.hotKeyManager = manager
	}

	func applicationWillTerminate(_ notification: Notification) {
		hotKeyManager?.unregister()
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
