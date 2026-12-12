/// Read the routes for one destination prefix as interface aliases.
///
/// The native IP Helper table is the authoritative, sub-millisecond source and
/// replaced a `Get-NetRoute` PowerShell round trip that cost 2.7s on an idle
/// host (PowerShell startup plus a CIM query). PowerShell stays as a fallback
/// for hosts where the table query fails, so route safety never depends on the
/// fast path succeeding.
#[cfg(target_os = "windows")]
fn windows_get_route_aliases(destination_prefix: &str) -> crate::Result<Vec<String>> {
    match windows_route_aliases_from_table(destination_prefix) {
        Ok(aliases) => Ok(aliases),
        Err(error) => {
            warn!(
                "Native Windows route query failed for {destination_prefix}: {error}; falling back to Get-NetRoute"
            );
            windows_get_route_aliases_powershell(destination_prefix)
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_route_aliases_from_table(destination_prefix: &str) -> crate::Result<Vec<String>> {
    use std::ptr::null_mut;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIpForwardTable2, MIB_IPFORWARD_TABLE2,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let (network, prefix_length) = windows_parse_destination_prefix(destination_prefix)?;
    let mut table: *mut MIB_IPFORWARD_TABLE2 = null_mut();
    let status = unsafe { GetIpForwardTable2(AF_INET, &mut table) };
    if status != 0 || table.is_null() {
        return Err(crate::DaemonError::Network(format!(
            "GetIpForwardTable2 failed for {destination_prefix}: win32_error={status}"
        )));
    }

    // The OS owns the table buffer; read the fixed-size header once and then
    // treat `Table` as the variable-length array the API documents.
    let mut aliases: Vec<String> = Vec::new();
    unsafe {
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for row in rows {
            if !windows_row_matches_prefix(row, network, prefix_length) {
                continue;
            }
            if let Some(alias) =
                windows_interface_alias_from_luid(&row.InterfaceLuid, row.InterfaceIndex)
            {
                if !aliases.iter().any(|existing: &String| {
                    windows_interface_alias_eq(existing.as_str(), alias.as_str())
                }) {
                    aliases.push(alias);
                }
            }
        }
        FreeMibTable(table as *const std::ffi::c_void);
    }
    Ok(aliases)
}

#[cfg(target_os = "windows")]
fn windows_row_matches_prefix(
    row: &windows_sys::Win32::NetworkManagement::IpHelper::MIB_IPFORWARD_ROW2,
    network: Ipv4Addr,
    prefix_length: u8,
) -> bool {
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    if row.DestinationPrefix.PrefixLength != prefix_length {
        return false;
    }
    // `SOCKADDR_INET` is a union; the family tag decides which member is valid.
    if unsafe { row.DestinationPrefix.Prefix.si_family } != AF_INET {
        return false;
    }
    // `S_addr` is network byte order, which is what `Ipv4Addr::from(u32)` expects.
    let address = Ipv4Addr::from(unsafe {
        u32::from_be(row.DestinationPrefix.Prefix.Ipv4.sin_addr.S_un.S_addr)
    });
    address == network
}

/// Resolve the adapter alias for one route row.
///
/// Route rows are keyed by LUID, while the route manager and diagnostics speak
/// aliases. The adapter *name* is used only when the alias lookup fails, so a
/// renamed adapter degrades to a possible mismatch instead of a silently
/// missing route.
#[cfg(target_os = "windows")]
fn windows_interface_alias_from_luid(
    luid: &windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH,
    interface_index: u32,
) -> Option<String> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        ConvertInterfaceLuidToAlias, ConvertInterfaceLuidToNameW,
    };

    fn wide_to_string(buffer: &[u16]) -> Option<String> {
        let length = buffer.iter().position(|unit| *unit == 0)?;
        if length == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buffer[..length]))
    }

    // IF_MAX_STRING_SIZE + 1
    let mut alias = [0u16; 257];
    if unsafe { ConvertInterfaceLuidToAlias(luid, alias.as_mut_ptr(), alias.len()) } == 0 {
        if let Some(alias) = wide_to_string(&alias) {
            return Some(alias);
        }
    }
    let mut name = [0u16; 257];
    if unsafe { ConvertInterfaceLuidToNameW(luid, name.as_mut_ptr(), name.len()) } == 0 {
        if let Some(name) = wide_to_string(&name) {
            debug!(
                "Windows route row interface index {interface_index} has no alias; using adapter name {name}"
            );
            return Some(name);
        }
    }
    None
}

#[cfg(any(target_os = "windows", test))]
fn windows_parse_destination_prefix(destination_prefix: &str) -> crate::Result<(Ipv4Addr, u8)> {
    let (address, length) = destination_prefix.split_once('/').ok_or_else(|| {
        crate::DaemonError::Network(format!(
            "invalid Windows route prefix: {destination_prefix}"
        ))
    })?;
    let address: Ipv4Addr = address.parse().map_err(|_| {
        crate::DaemonError::Network(format!(
            "invalid Windows route address: {destination_prefix}"
        ))
    })?;
    let length: u8 = length.parse().map_err(|_| {
        crate::DaemonError::Network(format!(
            "invalid Windows route prefix length: {destination_prefix}"
        ))
    })?;
    if length > 32 {
        return Err(crate::DaemonError::Network(format!(
            "invalid Windows route prefix length: {destination_prefix}"
        )));
    }
    Ok((address, length))
}

#[cfg(target_os = "windows")]
fn windows_get_route_aliases_powershell(
    destination_prefix: &str,
) -> crate::Result<Vec<String>> {
    let output = windows_powershell_output(&format!(
        "$ErrorActionPreference = 'SilentlyContinue'; Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '{}' -ErrorAction SilentlyContinue 2>$null | ForEach-Object {{ $_.InterfaceAlias }}; exit 0",
        ps_quote(destination_prefix)
    ), WINDOWS_ROUTE_QUERY_TIMEOUT)?;

    if !output.status.success() {
        return Err(crate::DaemonError::Network(format!(
            "Get-NetRoute failed for {destination_prefix}: {}",
            command_failure_detail(&output)
        )));
    }

    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect())
}

#[cfg(target_os = "windows")]
fn windows_remove_stale_managed_routes(
    destination_prefix: &str,
    current_interface: &str,
    aliases: &[String],
) -> bool {
    let stale_aliases: Vec<&str> = aliases
        .iter()
        .map(String::as_str)
        .filter(|alias| !windows_interface_alias_eq(alias, current_interface))
        .filter(|alias| windows_is_managed_interface_alias(alias))
        .collect();

    for alias in &stale_aliases {
        info!(
            "Removing stale Windows route for {destination_prefix} via {alias} before using {current_interface}"
        );
        let _ = windows_netsh_delete_route(destination_prefix, alias);
    }

    !stale_aliases.is_empty()
}

#[cfg(any(target_os = "windows", test))]
fn windows_is_managed_interface_alias(alias: &str) -> bool {
    let alias = alias.trim().to_ascii_lowercase();
    alias == "p2wlan"
        || alias.starts_with("p2wlan-")
        || alias.starts_with("p2pnet")
        || alias.starts_with("p2r")
}

#[cfg(target_os = "windows")]
fn windows_route_already_exists(output: &std::process::Output) -> bool {
    windows_route_already_exists_message(
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_route_already_exists_message(stdout: &str, stderr: &str) -> bool {
    let text = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    text.contains("already exists")
        || text.contains("object already exists")
        || text.contains("对象已存在")
        || text.contains("物件已存在")
        || text.contains("路由已存在")
        || (text.contains("msft_netroute") && text.contains("system error 87"))
}

#[cfg(any(target_os = "windows", test))]
fn windows_netsh_route_output_has_interface(
    stdout: &str,
    destination_prefix: &str,
    interface: &str,
) -> bool {
    let interface = interface.to_ascii_lowercase();
    stdout.lines().any(|line| {
        line.contains(destination_prefix) && line.to_ascii_lowercase().contains(&interface)
    })
}

#[cfg(target_os = "windows")]
fn windows_interface_alias_eq(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

#[cfg(any(target_os = "windows", test))]
fn windows_icmp_echo_rule_name(destination_prefix: &str, interface: &str) -> String {
    use sha2::{Digest, Sha256};
    let identity = format!(
        "p2wlan-icmpv4-v2\0{}\0{}",
        destination_prefix,
        interface.trim().to_ascii_lowercase()
    );
    format!(
        "P2WLAN-ICMPv4-{}",
        hex::encode(Sha256::digest(identity.as_bytes()))
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_icmp_echo_firewall_script(destination_prefix: &str, interface: &str) -> String {
    format!(
        "$name = '{}'\n$cidr = '{}'\n$interface = '{}'\n{}",
        ps_quote(&windows_icmp_echo_rule_name(destination_prefix, interface)),
        ps_quote(destination_prefix),
        ps_quote(interface),
        include_str!("icmp_echo.ps1"),
    )
}

/// Build the `netsh advfirewall firewall <action> rule` argument vector.
///
/// `netsh advfirewall` is used instead of `Get-NetFirewallRule`/`Set-NetFirewallRule`
/// because the CIM module load plus a persistent-store scan cost 4.6s on an idle
/// host; a netsh call against the same store is ~100ms. The rule keeps the same
/// name and the room CIDR scoping. `netsh` cannot scope by interface alias, so a
/// rule created here is scoped by local/remote address only; an existing rule
/// created by the PowerShell path keeps its interface filter when updated.
#[cfg(any(target_os = "windows", test))]
fn windows_netsh_icmp_rule_args(action: &str, name: &str, cidr: &str) -> Vec<String> {
    let mut args = vec![
        "advfirewall".to_string(),
        "firewall".to_string(),
        action.to_string(),
        "rule".to_string(),
        format!("name={name}"),
    ];
    if action == "set" {
        args.push("new".to_string());
    }
    args.extend([
        "dir=in".to_string(),
        "action=allow".to_string(),
        "protocol=icmpv4:8,any".to_string(),
        format!("localip={cidr}"),
        format!("remoteip={cidr}"),
        "enable=yes".to_string(),
        "profile=any".to_string(),
        "edge=no".to_string(),
    ]);
    args
}

#[cfg(target_os = "windows")]
fn windows_ensure_icmp_echo_firewall_rule(destination_prefix: &str, interface: &str) {
    let rule_name = windows_icmp_echo_rule_name(destination_prefix, interface);
    if windows_netsh_ensure_icmp_rule(&rule_name, destination_prefix) {
        info!(
            "Windows firewall rule ensured for ICMPv4 echo on {interface} ({destination_prefix})"
        );
        return;
    }
    // Hosts that reject the netsh ICMPv4 filter syntax keep the established
    // PowerShell path instead of silently losing peer ICMP reachability.
    warn!(
        event = "overlay_icmp_firewall_netsh_failed",
        interface,
        cidr = destination_prefix,
        "netsh could not ensure the Windows firewall ICMPv4 echo rule; falling back to PowerShell"
    );
    windows_ensure_icmp_echo_firewall_rule_powershell(destination_prefix, interface);
}

#[cfg(target_os = "windows")]
fn windows_netsh_ensure_icmp_rule(rule_name: &str, cidr: &str) -> bool {
    // `set` is the idempotent update path and only fails when the rule is
    // absent, which keeps the common case to a single netsh invocation.
    if windows_netsh_advfirewall(&windows_netsh_icmp_rule_args("set", rule_name, cidr)) {
        return true;
    }
    windows_netsh_advfirewall(&windows_netsh_icmp_rule_args("add", rule_name, cidr))
}

#[cfg(target_os = "windows")]
fn windows_netsh_advfirewall(args: &[String]) -> bool {
    let output = windows_command_output_with_timeout(
        {
            let mut command = windows_hidden_command("netsh.exe");
            command.args(args);
            command
        },
        std::time::Duration::from_secs(8),
    );

    match output {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            debug!(
                "netsh advfirewall failed: {}",
                command_failure_detail(&output)
            );
            false
        }
        Err(err) => {
            debug!("Could not run netsh advfirewall: {err}");
            false
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_ensure_icmp_echo_firewall_rule_powershell(
    destination_prefix: &str,
    interface: &str,
) {
    let output = windows_powershell_output(
        &windows_icmp_echo_firewall_script(destination_prefix, interface),
        std::time::Duration::from_secs(8),
    );

    match output {
        Ok(output) if output.status.success() => {
            info!("Windows firewall rule ensured for ICMPv4 echo on {interface} ({destination_prefix})");
        }
        Ok(output) => {
            warn!(
                event = "overlay_icmp_firewall_failed",
                interface,
                cidr = destination_prefix,
                "Could not ensure Windows firewall ICMPv4 echo rule: {}",
                command_failure_detail(&output)
            );
        }
        Err(err) => {
            warn!(
                event = "overlay_icmp_firewall_failed",
                interface,
                cidr = destination_prefix,
                "Could not run Windows firewall ICMPv4 echo rule command: {err}"
            );
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_netsh_route_exists_on_interface(destination_prefix: &str, interface: &str) -> bool {
    let output = windows_command_output_with_timeout(
        {
            let mut command = windows_hidden_command("netsh.exe");
            command
                .args(["interface", "ipv4", "show", "route"])
                .arg("level=verbose")
                .arg("store=active");
            command
        },
        std::time::Duration::from_secs(8),
    );

    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            windows_netsh_route_output_has_interface(&stdout, destination_prefix, interface)
        }
        Ok(output) => {
            warn!(
                "Could not query Windows route table with netsh for {destination_prefix} via {interface}: {}",
                command_failure_detail(&output)
            );
            false
        }
        Err(err) => {
            warn!(
                "Could not run netsh route query for {destination_prefix} via {interface}: {err}"
            );
            false
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_netsh_add_route(
    destination_prefix: &str,
    interface: &str,
    network: Ipv4Addr,
    mask: Ipv4Addr,
    manager: &RouteManager,
) -> crate::Result<()> {
    let output = windows_command_output_with_timeout(
        {
            let mut command = windows_hidden_command("netsh.exe");
            command
                .args(["interface", "ipv4", "add", "route"])
                .arg(format!("prefix={destination_prefix}"))
                .arg(format!("interface={interface}"))
                .arg("nexthop=0.0.0.0")
                .arg("store=active");
            command
        },
        std::time::Duration::from_secs(8),
    )
    .map_err(|error| {
        crate::DaemonError::Network(format!("failed to run netsh route add: {error}"))
    })?;

    if output.status.success() {
        if let Ok(mut added) = manager.routes_added.lock() {
            added.push((network, mask));
        }
        info!("Windows route for {destination_prefix} via {interface} added using netsh");
        return Ok(());
    }

    if windows_route_already_exists(&output) {
        let existing_after = windows_get_route_aliases(destination_prefix).unwrap_or_default();
        if existing_after.is_empty()
            || existing_after
                .iter()
                .any(|alias| windows_interface_alias_eq(alias, interface))
        {
            if let Ok(mut added) = manager.routes_added.lock() {
                added.push((network, mask));
            }
            info!(
                "Windows route for {destination_prefix} via {interface} already exists after netsh add"
            );
            return Ok(());
        }
        return Err(crate::DaemonError::Network(format!(
            "routing conflict: route to {destination_prefix} already exists on another interface: {}",
            existing_after.join(", ")
        )));
    }

    if windows_netsh_route_exists_on_interface(destination_prefix, interface) {
        if let Ok(mut added) = manager.routes_added.lock() {
            added.push((network, mask));
        }
        info!(
            "Windows route for {destination_prefix} via {interface} exists after netsh add failure"
        );
        return Ok(());
    }

    Err(crate::DaemonError::Network(format!(
        "netsh route add failed for {destination_prefix} via {interface}: {}",
        command_failure_detail(&output)
    )))
}

#[cfg(target_os = "windows")]
fn windows_netsh_delete_route(destination_prefix: &str, interface: &str) -> bool {
    let output = windows_command_output_with_timeout(
        {
            let mut command = windows_hidden_command("netsh.exe");
            command
                .args(["interface", "ipv4", "delete", "route"])
                .arg(format!("prefix={destination_prefix}"))
                .arg(format!("interface={interface}"))
                .arg("nexthop=0.0.0.0")
                .arg("store=active");
            command
        },
        std::time::Duration::from_secs(8),
    );

    match output {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            info!(
                "Windows route for {destination_prefix} via {interface} was not removed: {}",
                command_failure_detail(&output)
            );
            false
        }
        Err(err) => {
            warn!("Could not run netsh route delete for {destination_prefix} via {interface}: {err}");
            false
        }
    }
}

/// Last-resort route install used when netsh fails.
///
/// `New-NetRoute` covers hosts where the netsh route verbs are unavailable, at
/// the cost of one PowerShell process. It is never on the startup readiness
/// path.
#[cfg(target_os = "windows")]
fn windows_powershell_add_route(
    destination_prefix: &str,
    interface: &str,
    network: Ipv4Addr,
    mask: Ipv4Addr,
    manager: &RouteManager,
    netsh_error: &str,
) -> crate::Result<()> {
    let route_script = format!(
        "$ErrorActionPreference = 'Stop'; New-NetRoute -DestinationPrefix '{}' -InterfaceAlias '{}' -NextHop '0.0.0.0' -PolicyStore ActiveStore -ErrorAction Stop | Out-Null",
        ps_quote(destination_prefix),
        ps_quote(interface)
    );
    let output = windows_powershell_output(&route_script, std::time::Duration::from_secs(8))
        .map_err(|error| {
            crate::DaemonError::Network(format!(
                "netsh route add failed for {destination_prefix} via {interface}: {netsh_error}; New-NetRoute fallback failed: {error}"
            ))
        })?;

    if output.status.success() {
        if let Ok(mut added) = manager.routes_added.lock() {
            added.push((network, mask));
        }
        info!(
            "Windows route for {destination_prefix} via {interface} added using New-NetRoute fallback"
        );
        return Ok(());
    }

    if windows_route_already_exists(&output) {
        let existing_after = windows_get_route_aliases(destination_prefix).unwrap_or_default();
        if existing_after.is_empty()
            || existing_after
                .iter()
                .any(|alias| windows_interface_alias_eq(alias, interface))
        {
            if let Ok(mut added) = manager.routes_added.lock() {
                added.push((network, mask));
            }
            info!(
                "Windows route for {destination_prefix} via {interface} already exists — treating New-NetRoute as idempotent"
            );
            return Ok(());
        }
        return Err(crate::DaemonError::Network(format!(
            "routing conflict: route to {destination_prefix} already exists on another interface: {}",
            existing_after.join(", ")
        )));
    }

    Err(crate::DaemonError::Network(format!(
        "netsh route add failed for {destination_prefix} via {interface}: {netsh_error}; New-NetRoute failed: {}",
        command_failure_detail(&output)
    )))
}

#[cfg(target_os = "windows")]
fn command_failure_detail(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    match (stderr.is_empty(), stdout.is_empty(), output.status.code()) {
        (false, false, code) => format!(
            "exit={}; stderr={}; stdout={}",
            code.map_or_else(|| "unknown".to_string(), |code| code.to_string()),
            stderr,
            stdout
        ),
        (false, true, code) => format!(
            "exit={}; stderr={}",
            code.map_or_else(|| "unknown".to_string(), |code| code.to_string()),
            stderr
        ),
        (true, false, code) => format!(
            "exit={}; stdout={}",
            code.map_or_else(|| "unknown".to_string(), |code| code.to_string()),
            stdout
        ),
        (true, true, code) => format!(
            "exit={}; no command output",
            code.map_or_else(|| "unknown".to_string(), |code| code.to_string())
        ),
    }
}

#[cfg(any(target_os = "windows", test))]
fn ps_quote(value: &str) -> String {
    value.replace('\'', "''")
}

#[cfg(target_os = "windows")]
fn windows_powershell_command(script: &str) -> Command {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let mut command = Command::new("powershell.exe");
    command.creation_flags(CREATE_NO_WINDOW).args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        script,
    ]);
    command
}

#[cfg(target_os = "windows")]
fn windows_powershell_output(
    script: &str,
    timeout: std::time::Duration,
) -> crate::Result<std::process::Output> {
    windows_command_output_with_timeout(windows_powershell_command(script), timeout).map_err(
        |error| {
            crate::DaemonError::Network(format!(
                "PowerShell command timed out or failed after {:?}: {error}",
                timeout
            ))
        },
    )
}

#[cfg(target_os = "windows")]
fn windows_hidden_command(program: &str) -> Command {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(target_os = "windows")]
fn windows_command_output_with_timeout(
    mut command: Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    use std::io;
    use std::process::Stdio;

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let started = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return child.wait_with_output();
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("command exceeded {:?}", timeout),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
