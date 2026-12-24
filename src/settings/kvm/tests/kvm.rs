use super::*;

#[test]
fn manual_actions_require_a_private_ipv4_address() {
    for invalid in [
        "",
        "192.168.1",
        "192.168.1.256",
        "10.1.2.3:80",
        "::1",
        "127.0.0.1",
        "8.8.8.8",
    ] {
        assert!(parse_peer(invalid).is_none());
    }
    assert_eq!(
        parse_peer(" 192.168.1.2 ").unwrap().octets(),
        [192, 168, 1, 2]
    );
}

#[test]
fn peer_input_only_accepts_ascii_digits_and_dots() {
    let mut ip = String::new();
    for key in ["1", "a", "９", "9", "2", "。", ".", ":", " ", "10", "1"] {
        ip = edit_input(&ip, key, true);
    }
    assert_eq!(ip, "192.1");
    assert_eq!(edit_input(&ip, "", true), "192.");
    let full = "192.168.100.123";
    assert_eq!(edit_input(full, "4", true), full);
}

#[test]
fn code_input_only_accepts_six_ascii_letters_and_digits() {
    let mut code = String::new();
    for key in ["a", "B", "-", "配", " ", "12", "3", "d", "4", "5", "6"] {
        code = edit_input(&code, key, false);
    }
    assert_eq!(code, "AB3D45");
    assert_eq!(edit_input(&code, "", false), "AB3D4");
    assert_eq!(edit_input("", "", false), "");
}

#[test]
fn pairing_codes_are_six_ascii_characters() -> Result<()> {
    for _ in 0..32 {
        let code = identity::code()?;
        assert!(!code.iter().any(|b| b"01ILOBGQSZ".contains(b)));
        assert!(code.iter().any(u8::is_ascii_digit) && code.iter().any(u8::is_ascii_uppercase));
        assert!(
            code.iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        );
        assert_eq!(parse_code(std::str::from_utf8(&code)?)?, code);
    }
    assert_eq!(parse_code(" a1b2c3 ")?, *b"A1B2C3");
    for bad in ["123", "A1B2C3D", "123-45", "请配对"] {
        assert!(parse_code(bad).is_err());
    }
    Ok(())
}

#[test]
fn absolute_pointer_preserves_each_pixel() {
    for width in [2, 1366, 1920, 3840, 7680, 65535] {
        for x in 0..width {
            let normalized = scale(x, width, 65536);
            assert_eq!(
                (i64::from(normalized) * i64::from(width)) >> 16,
                i64::from(x)
            );
        }
    }
}
