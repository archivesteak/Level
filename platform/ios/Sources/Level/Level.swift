import LevelCore

/// Level, a map engine for apps.
public enum Level {
    /// The version of the native engine that's linked in.
    public static var version: String {
        String(cString: lvl_version())
    }
}
