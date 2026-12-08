//! Windows Settings pages and classic Control Panel tools: "bluetooth", "wifi", "display"…
//! A static table; opening one is a plain ShellExecute of an `ms-settings:` URI or a system tool.

pub struct Page {
    pub name: &'static str,
    pub detail: &'static str,
    /// What to launch: a URI, or "file args" (split at the first space).
    pub cmd: &'static str,
    /// Segoe Fluent Icons glyph.
    pub glyph: &'static str,
    /// Extra lower-case names it matches (the display name always matches).
    pub words: &'static [&'static str],
}

const fn p(
    name: &'static str,
    detail: &'static str,
    cmd: &'static str,
    glyph: &'static str,
    words: &'static [&'static str],
) -> Page {
    Page { name, detail, cmd, glyph, words }
}

const S: &str = "Windows Settings";
const NET: &str = "Settings › Network & internet";
const DEV: &str = "Settings › Bluetooth & devices";
const SYS: &str = "Settings › System";
const PERS: &str = "Settings › Personalization";
const APPS: &str = "Settings › Apps";
const ACC: &str = "Settings › Accounts";
const TIME: &str = "Settings › Time & language";
const EASE: &str = "Settings › Accessibility";
const PRIV: &str = "Settings › Privacy & security";
const CP: &str = "Control Panel";

pub const PAGES: &[Page] = &[
    // Network & internet
    p("Network & internet", S, "ms-settings:network", "\u{E774}", &["internet", "network", "connection"]),
    p("Wi-Fi", NET, "ms-settings:network-wifi", "\u{E701}", &["wifi", "wireless", "wlan"]),
    p("Ethernet", NET, "ms-settings:network-ethernet", "\u{E839}", &["lan", "cable"]),
    p("VPN", NET, "ms-settings:network-vpn", "\u{E705}", &[]),
    p("Mobile hotspot", NET, "ms-settings:network-mobilehotspot", "\u{E88A}", &["hotspot", "tethering"]),
    p("Airplane mode", NET, "ms-settings:network-airplanemode", "\u{E709}", &["flight mode"]),
    p("Proxy", NET, "ms-settings:network-proxy", "\u{E774}", &[]),
    p("Advanced network settings", NET, "ms-settings:network-advancedsettings", "\u{E839}", &["network adapters", "network reset"]),
    p("Data usage", NET, "ms-settings:datausage", "\u{E774}", &[]),
    // Bluetooth & devices
    p("Bluetooth & devices", S, "ms-settings:bluetooth", "\u{E702}", &["bluetooth", "devices", "pair", "headphones"]),
    p("Printers & scanners", DEV, "ms-settings:printers", "\u{E749}", &["printer", "scanner"]),
    p("Mouse", DEV, "ms-settings:mousetouchpad", "\u{E962}", &["pointer speed", "scroll"]),
    p("Touchpad", DEV, "ms-settings:devices-touchpad", "\u{E962}", &["trackpad", "gestures"]),
    p("Typing", DEV, "ms-settings:typing", "\u{E765}", &["keyboard", "autocorrect", "spell check"]),
    p("Pen & Windows Ink", DEV, "ms-settings:pen", "\u{EDC6}", &["pen"]),
    p("Cameras", DEV, "ms-settings:camera", "\u{E722}", &["camera", "webcam"]),
    p("USB", DEV, "ms-settings:usb", "\u{E88E}", &[]),
    p("AutoPlay", DEV, "ms-settings:autoplay", "\u{E768}", &[]),
    // System
    p("Display", SYS, "ms-settings:display", "\u{E7F4}", &["screen", "resolution", "scaling", "monitor", "hdr", "refresh rate"]),
    p("Night light", SYS, "ms-settings:nightlight", "\u{E708}", &["blue light"]),
    p("Sound", SYS, "ms-settings:sound", "\u{E767}", &["audio", "speakers", "microphone", "output device"]),
    p("Volume mixer", SYS, "ms-settings:apps-volume", "\u{E767}", &["volume", "app volume"]),
    p("Notifications", SYS, "ms-settings:notifications", "\u{E7E7}", &["do not disturb", "focus"]),
    p("Power & battery", SYS, "ms-settings:powersleep", "\u{E83F}", &["power", "battery", "battery saver", "screen timeout", "power mode"]),
    p("Storage", SYS, "ms-settings:storagesense", "\u{EDA2}", &["disk space", "storage sense", "free up space"]),
    p("Multitasking", SYS, "ms-settings:multitasking", "\u{E7C4}", &["snap", "alt tab", "virtual desktops"]),
    p("Clipboard", SYS, "ms-settings:clipboard", "\u{E77F}", &["clipboard history"]),
    p("Remote Desktop", SYS, "ms-settings:remotedesktop", "\u{E7F4}", &["rdp"]),
    p("Troubleshoot", SYS, "ms-settings:troubleshoot", "\u{E90F}", &["troubleshooter", "fix"]),
    p("Recovery", SYS, "ms-settings:recovery", "\u{E777}", &["reset this pc", "factory reset"]),
    p("Activation", SYS, "ms-settings:activation", "\u{E8D7}", &["product key", "license"]),
    p("About", SYS, "ms-settings:about", "\u{E946}", &["about this pc", "pc name", "rename pc", "system info", "specs"]),
    p("For developers", SYS, "ms-settings:developers", "\u{EC7A}", &["developer mode", "dev mode"]),
    // Personalization
    p("Personalization", S, "ms-settings:personalization", "\u{E771}", &["personalize"]),
    p("Background", PERS, "ms-settings:personalization-background", "\u{E771}", &["wallpaper", "desktop background"]),
    p("Colors", PERS, "ms-settings:colors", "\u{E790}", &["accent color", "colour", "transparency"]),
    p("Themes", PERS, "ms-settings:themes", "\u{E771}", &["theme", "desktop icons", "cursor"]),
    p("Lock screen", PERS, "ms-settings:lockscreen", "\u{E72E}", &[]),
    p("Start", PERS, "ms-settings:personalization-start", "\u{E8FC}", &["start menu"]),
    p("Taskbar", PERS, "ms-settings:taskbar", "\u{E90E}", &["system tray", "tray icons"]),
    p("Fonts", PERS, "ms-settings:fonts", "\u{E8D2}", &["font"]),
    // Apps
    p("Installed apps", APPS, "ms-settings:appsfeatures", "\u{E71D}", &["apps", "apps & features", "uninstall", "remove program"]),
    p("Default apps", APPS, "ms-settings:defaultapps", "\u{E71D}", &["default browser", "open with", "file associations"]),
    p("Startup apps", APPS, "ms-settings:startupapps", "\u{E768}", &["startup", "autostart", "run at login"]),
    p("Optional features", APPS, "ms-settings:optionalfeatures", "\u{E71D}", &[]),
    // Accounts
    p("Accounts", S, "ms-settings:yourinfo", "\u{E77B}", &["account", "your info", "profile picture"]),
    p("Sign-in options", ACC, "ms-settings:signinoptions", "\u{E8D7}", &["password", "pin", "windows hello", "fingerprint", "face"]),
    p("Email & accounts", ACC, "ms-settings:emailandaccounts", "\u{E715}", &["email"]),
    // Time & language
    p("Date & time", TIME, "ms-settings:dateandtime", "\u{E823}", &["time", "date", "time zone", "clock"]),
    p("Language & region", TIME, "ms-settings:regionlanguage", "\u{E8C1}", &["language", "region", "input method", "keyboard layout"]),
    p("Speech", TIME, "ms-settings:speech", "\u{E720}", &["voice"]),
    // Gaming
    p("Game Mode", S, "ms-settings:gaming-gamemode", "\u{E7FC}", &["gaming", "game bar"]),
    // Accessibility
    p("Accessibility", S, "ms-settings:easeofaccess", "\u{E776}", &["ease of access"]),
    p("Text size", EASE, "ms-settings:easeofaccess-display", "\u{E8D2}", &["font size", "bigger text"]),
    p("Magnifier", EASE, "ms-settings:easeofaccess-magnifier", "\u{E71E}", &["zoom"]),
    p("Narrator", EASE, "ms-settings:easeofaccess-narrator", "\u{E776}", &["screen reader"]),
    // Privacy & security
    p("Privacy & security", S, "ms-settings:privacy", "\u{E72E}", &["privacy", "permissions"]),
    p("Location", PRIV, "ms-settings:privacy-location", "\u{E81D}", &["gps"]),
    p("Microphone privacy", PRIV, "ms-settings:privacy-microphone", "\u{E720}", &["microphone access", "mic"]),
    p("Camera privacy", PRIV, "ms-settings:privacy-webcam", "\u{E722}", &["camera access", "webcam access"]),
    p("Windows Security", PRIV, "ms-settings:windowsdefender", "\u{EA18}", &["antivirus", "defender", "firewall", "virus"]),
    // Windows Update
    p("Windows Update", S, "ms-settings:windowsupdate", "\u{E895}", &["update", "updates", "check for updates"]),
    // Classic tools
    p("Control Panel", CP, "control.exe", "\u{E713}", &[]),
    p("Device Manager", CP, "devmgmt.msc", "\u{E772}", &["drivers"]),
    p("Network Connections", CP, "ncpa.cpl", "\u{E839}", &["adapter settings", "network adapters", "ip address"]),
    p("Environment Variables", CP, "rundll32.exe sysdm.cpl,EditEnvironmentVariables", "\u{E713}", &["env vars", "path variable"]),
    p("System Properties", CP, "SystemPropertiesAdvanced.exe", "\u{E713}", &["advanced system settings", "virtual memory", "page file"]),
    p("Programs and Features", CP, "appwiz.cpl", "\u{E71D}", &["add remove programs"]),
    p("Sound Control Panel", CP, "mmsys.cpl", "\u{E767}", &["playback devices", "recording devices"]),
    p("Power Options", CP, "powercfg.cpl", "\u{E83F}", &["power plan", "lid close"]),
    p("Disk Management", CP, "diskmgmt.msc", "\u{EDA2}", &["partitions", "format drive"]),
    p("Services", CP, "services.msc", "\u{E713}", &[]),
    p("Event Viewer", CP, "eventvwr.msc", "\u{E713}", &["event log"]),
    p("Task Scheduler", CP, "taskschd.msc", "\u{E787}", &["scheduled tasks"]),
    p("Credential Manager", CP, "control.exe /name Microsoft.CredentialManager", "\u{E8D7}", &["saved passwords", "credentials"]),
];

/// Launch a page's `cmd`: "file" or "file args".
pub fn open(cmd: &str) -> bool {
    let (file, args) = cmd.split_once(' ').unwrap_or((cmd, ""));
    crate::shell::exec(file, args)
}
