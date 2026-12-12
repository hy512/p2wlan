#[test]
fn windows_icmp_rules_are_scoped_to_both_room_and_interface() {
    let first = windows_icmp_echo_rule_name("10.21.1.0/24", "p2rfirst");
    assert_ne!(
        first,
        windows_icmp_echo_rule_name("10.21.2.0/24", "p2rfirst")
    );
    assert_ne!(
        first,
        windows_icmp_echo_rule_name("10.21.1.0/24", "p2rsecond")
    );
    assert_eq!(
        first,
        windows_icmp_echo_rule_name("10.21.1.0/24", "P2RFIRST")
    );
    assert!(first.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
}

#[test]
fn windows_icmp_update_repairs_filters_instead_of_only_enabling_a_shared_rule() {
    let script = windows_icmp_echo_firewall_script("10.21.2.0/24", "p2r'quoted");
    assert!(script.contains("$interface = 'p2r''quoted'"));
    assert!(script.contains("LocalAddress = $cidr"));
    assert!(script.contains("RemoteAddress = $cidr"));
    assert!(script.contains("InterfaceAlias ="));
    assert!(script.contains("IcmpType = '8'"));
    assert!(script.contains("Set-NetFirewallRule @parameters"));
    assert!(!script.contains("-DisplayName $name"));
    assert!(!script.contains("Enable-NetFirewallRule"));
}

#[test]
fn windows_netsh_icmp_rule_args_scope_the_room_cidr() {
    let set = windows_netsh_icmp_rule_args("set", "P2WLAN-ICMPv4-abc", "10.21.1.0/24");
    assert_eq!(
        &set[..6],
        [
            "advfirewall".to_string(),
            "firewall".to_string(),
            "set".to_string(),
            "rule".to_string(),
            "name=P2WLAN-ICMPv4-abc".to_string(),
            "new".to_string(),
        ]
    );
    for expected in [
        "dir=in",
        "action=allow",
        "protocol=icmpv4:8,any",
        "localip=10.21.1.0/24",
        "remoteip=10.21.1.0/24",
        "enable=yes",
        "profile=any",
        "edge=no",
    ] {
        assert!(
            set.iter().any(|arg| arg == expected),
            "missing {expected} in {set:?}"
        );
    }

    let add = windows_netsh_icmp_rule_args("add", "P2WLAN-ICMPv4-abc", "10.21.1.0/24");
    assert_eq!(add[2], "add");
    assert!(!add.iter().any(|arg| arg == "new"));
    assert_eq!(add.len(), set.len() - 1);
}

#[test]
fn windows_destination_prefix_parsing_rejects_malformed_input() {
    let (network, length) = windows_parse_destination_prefix("10.21.1.0/24").expect("valid prefix");
    assert_eq!(network, Ipv4Addr::new(10, 21, 1, 0));
    assert_eq!(length, 24);

    for invalid in ["10.21.1.0", "10.21.1.0/33", "not-an-ip/24", "10.21.1.0/x"] {
        assert!(
            windows_parse_destination_prefix(invalid).is_err(),
            "{invalid} must be rejected"
        );
    }
}
