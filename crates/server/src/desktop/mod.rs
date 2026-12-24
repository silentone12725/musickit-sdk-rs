//! What the desktop is told: media keys (MPRIS) and notifications.

#[cfg(target_os = "linux")]
pub mod mpris;

/// The name shown to the desktop: `MUSICKIT_APP_NAME`, else "MusicKit".
pub fn app_name() -> String {
    std::env::var("MUSICKIT_APP_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "MusicKit".to_owned())
}

/// [`app_name`] as a D-Bus name element.
pub fn bus_name() -> String {
    bus_element(&app_name())
}

fn bus_element(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    if s.starts_with(|c: char| c.is_ascii_alphabetic()) {
        s
    } else {
        format!("app{s}")
    }
}

/// Shows a desktop notification; `previous` is the id to replace. Returns the id, 0 when there is no notification service.
#[cfg(target_os = "linux")]
pub fn notify(previous: u32, title: &str, body: &str) -> u32 {
    let hints = std::collections::HashMap::<&str, zbus::zvariant::Value<'_>>::new();
    zbus::blocking::Connection::session()
        .and_then(|c| {
            c.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(app_name(), previous, "", title, body, Vec::<&str>::new(), hints, -1i32),
            )?
            .body()
            .deserialize::<u32>()
        })
        .unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
pub fn notify(_: u32, _: &str, _: &str) -> u32 {
    0
}

#[cfg(test)]
mod tests {
    #[test]
    fn any_name_is_a_bus_element() {
        assert_eq!(super::bus_element("My Player!"), "myplayer");
        assert_eq!(super::bus_element("1x"), "app1x");
        assert_eq!(super::bus_element("é"), "app");
    }
}
