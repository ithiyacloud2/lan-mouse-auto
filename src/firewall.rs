#[cfg(windows)]
pub fn ensure_windows_firewall(port: u16) {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const RULE_NAME: &str = "LanMouseAuto";

    let ports = if port == lan_mouse_ipc::DEFAULT_PORT {
        format!("{port},{}", lan_mouse_ipc::DEFAULT_DISCOVERY_PORT)
    } else {
        format!(
            "{},{port},{}",
            lan_mouse_ipc::DEFAULT_PORT,
            lan_mouse_ipc::DEFAULT_DISCOVERY_PORT
        )
    };

    let rule_arg = format!("name={RULE_NAME}");
    let already_exists = Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", &rule_arg])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success());

    if already_exists && port == lan_mouse_ipc::DEFAULT_PORT {
        return;
    }

    let args: Vec<String> = if already_exists {
        vec![
            "advfirewall".into(),
            "firewall".into(),
            "set".into(),
            "rule".into(),
            rule_arg,
            "new".into(),
            format!("localport={ports}"),
        ]
    } else {
        vec![
            "advfirewall".into(),
            "firewall".into(),
            "add".into(),
            "rule".into(),
            rule_arg,
            "dir=in".into(),
            "action=allow".into(),
            "protocol=UDP".into(),
            format!("localport={ports}"),
            "profile=any".into(),
            "enable=yes".into(),
        ]
    };

    let ok = Command::new("netsh")
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success());

    if ok {
        log::info!("configured Windows Firewall rule {RULE_NAME} for UDP {ports}");
        return;
    }

    // Not elevated: prompt UAC once so the app works standalone without manual commands
    let joined = args
        .iter()
        .map(|a| format!("'{a}'"))
        .collect::<Vec<_>>()
        .join(",");
    let ps_cmd = format!(
        "Start-Process netsh -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList {joined}"
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

#[cfg(not(windows))]
pub fn ensure_windows_firewall(_port: u16) {}
