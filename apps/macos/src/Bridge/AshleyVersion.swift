import CAshley
import Foundation

public enum AshleyVersion {
	public static let string = String(cString: ashley_ffi_version())
}
