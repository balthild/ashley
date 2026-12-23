import AppKit

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
	private var panel: LauncherPanel?

	func applicationDidFinishLaunching(_ notification: Notification) {
		NSApp.setActivationPolicy(.accessory)

		let panel = LauncherPanel(contentRect: NSRect(x: 0, y: 0, width: 680, height: 60))
		panel.center()
		panel.makeKeyAndOrderFront(nil)
		self.panel = panel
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
