#[cfg(target_os = "windows")]
impl RouteManager {
    pub fn add_cidr_route(&self, cidr: &str) -> crate::Result<()> {
        if std::env::var("P2WLAN_DISABLE_TUN").as_deref() == Ok("1") {
            return Ok(());
        }

        let Some((network, mask)) = parse_cidr_to_ip_mask(cidr) else {
            return Err(crate::DaemonError::Network(format!(
                "invalid route CIDR: {cidr}"
            )));
        };
        let prefix = ip_mask_to_prefix(mask);
        let destination_prefix = format!("{network}/{prefix}");
        let interface = self.interface();

        let mut existing = windows_get_route_aliases(&destination_prefix).unwrap_or_else(|err| {
            warn!(
                "Windows route pre-check for {destination_prefix} failed: {err}; continuing with route install"
            );
            Vec::new()
        });
        if windows_remove_stale_managed_routes(&destination_prefix, &interface, &existing) {
            existing = windows_get_route_aliases(&destination_prefix).unwrap_or_else(|err| {
                warn!(
                    "Windows route query after stale cleanup for {destination_prefix} failed: {err}; continuing with route install"
                );
                Vec::new()
            });
        }

        if !existing.is_empty() {
            if existing
                .iter()
                .any(|alias| windows_interface_alias_eq(alias, &interface))
            {
                info!(
                    "Route for {destination_prefix} already exists on {interface} — treating as idempotent, not owned"
                );
                return Ok(());
            }
            return Err(crate::DaemonError::Network(format!(
                "routing conflict: route to {destination_prefix} already exists on another interface: {}",
                existing.join(", ")
            )));
        }

        if windows_netsh_route_exists_on_interface(&destination_prefix, &interface) {
            info!(
                "Route for {destination_prefix} already exists on {interface} according to netsh — treating as idempotent, not owned"
            );
            return Ok(());
        }

        // netsh is the primary installer: one ~100ms process instead of
        // `New-NetRoute`, whose PowerShell plus CIM start-up cost 4-6s and used
        // to sit on the daemon readiness path. New-NetRoute stays as the
        // fallback for hosts where the netsh route verbs are unavailable.
        info!("Adding Windows route for {destination_prefix} via {interface}");
        match windows_netsh_add_route(&destination_prefix, &interface, network, mask, self) {
            Ok(()) => Ok(()),
            Err(netsh_error) => {
                warn!(
                    "netsh route add did not complete for {destination_prefix} via {interface}: {netsh_error}; trying New-NetRoute fallback"
                );
                windows_powershell_add_route(
                    &destination_prefix,
                    &interface,
                    network,
                    mask,
                    self,
                    &netsh_error.to_string(),
                )
            }
        }
    }

    /// Ensure the inbound ICMPv4 echo rule that lets room peers ping this
    /// device.
    ///
    /// This is best effort and deliberately *not* part of route installation:
    /// the rule only affects peer ICMP reachability, while a firewall or CIM
    /// stall used to keep the daemon from ever reporting readiness.
    pub fn ensure_icmp_echo_firewall(&self, cidr: &str) {
        if std::env::var("P2WLAN_DISABLE_TUN").as_deref() == Ok("1") {
            return;
        }
        let Some((network, mask)) = parse_cidr_to_ip_mask(cidr) else {
            warn!("Skipping ICMPv4 firewall rule for invalid CIDR {cidr}");
            return;
        };
        let destination_prefix = format!("{network}/{}", ip_mask_to_prefix(mask));
        windows_ensure_icmp_echo_firewall_rule(&destination_prefix, &self.interface());
    }

    pub fn cleanup(&self) {
        if std::env::var("P2WLAN_DISABLE_TUN").as_deref() == Ok("1") {
            return;
        }

        let routes = {
            let mut added = self.routes_added.lock().unwrap();
            let routes_copy = added.clone();
            added.clear();
            routes_copy
        };

        for (network, mask) in routes {
            let destination_prefix = format!("{}/{}", network, ip_mask_to_prefix(mask));
            let interface = self.interface();
            info!("Cleaning up Windows route for {destination_prefix} via {interface}");
            let _ = windows_netsh_delete_route(&destination_prefix, &interface);
        }
    }

    /// Read the live system routing table for `cidr` and report its state.
    pub fn describe_overlay_route(&self, cidr: &str) -> RouteObservation {
        let expected = self.interface();
        let Some((network, mask)) = parse_cidr_to_ip_mask(cidr) else {
            return RouteObservation {
                cidr: cidr.to_string(),
                expected_interface: expected,
                actual_interface: None,
                state: RouteState::Unknown,
                owned: self.owns_cidr(cidr),
            };
        };
        let destination_prefix = format!("{network}/{}", ip_mask_to_prefix(mask));
        let aliases = match windows_get_route_aliases(&destination_prefix) {
            Ok(aliases) => aliases,
            Err(_) => {
                return RouteObservation {
                    cidr: cidr.to_string(),
                    expected_interface: expected,
                    actual_interface: None,
                    state: RouteState::Unknown,
                    owned: self.owns_cidr(cidr),
                };
            }
        };
        if aliases.is_empty() {
            return RouteObservation {
                cidr: cidr.to_string(),
                expected_interface: expected,
                actual_interface: None,
                state: RouteState::Missing,
                owned: self.owns_cidr(cidr),
            };
        }
        let on_expected = aliases
            .iter()
            .any(|alias| windows_interface_alias_eq(alias, &expected));
        let (state, actual) = if on_expected {
            (RouteState::Installed, aliases.into_iter().next())
        } else {
            (RouteState::Conflict, aliases.into_iter().next())
        };
        RouteObservation {
            cidr: cidr.to_string(),
            expected_interface: expected,
            actual_interface: actual,
            state,
            owned: self.owns_cidr(cidr),
        }
    }

    /// Remove only this process's owned route for `cidr`.
    pub fn remove_cidr_route(&self, cidr: &str) {
        if std::env::var("P2WLAN_DISABLE_TUN").as_deref() == Ok("1") {
            return;
        }
        if !self.owns_cidr(cidr) {
            return;
        }
        let Some((network, mask)) = parse_cidr_to_ip_mask(cidr) else {
            return;
        };
        let destination_prefix = format!("{network}/{}", ip_mask_to_prefix(mask));
        let interface = self.interface();
        info!("Removing owned Windows route for {destination_prefix} via {interface}");
        let _ = windows_netsh_delete_route(&destination_prefix, &interface);
        if let Ok(mut added) = self.routes_added.lock() {
            added.retain(|(ip, m)| *ip != network || *m != mask);
        }
    }
}

include!("windows/helpers.rs");

#[cfg(test)]
mod firewall_contract_tests {
    use super::*;
    include!("windows/firewall_tests.rs");
}
