// SPDX-License-Identifier: Apache-2.0
use munarium_compute_wire::{canonicalize, CanonicalError};

// RFC 8785 Appendix B, https://www.rfc-editor.org/rfc/rfc8785#appendix-B
#[test]
fn appendix_b() {
    for (bits, expected) in [
        (0, "0"),
        (0x8000000000000000, "0"),
        (1, "5e-324"),
        (0x8000000000000001, "-5e-324"),
        (0x7fefffffffffffff, "1.7976931348623157e+308"),
        (0xffefffffffffffff, "-1.7976931348623157e+308"),
        (0x4340000000000000, "9007199254740992"),
        (0xc340000000000000, "-9007199254740992"),
        (0x4430000000000000, "295147905179352830000"),
        (0x44b52d02c7e14af5, "9.999999999999997e+22"),
        (0x44b52d02c7e14af6, "1e+23"),
        (0x44b52d02c7e14af7, "1.0000000000000001e+23"),
        (0x444b1ae4d6e2ef4e, "999999999999999700000"),
        (0x444b1ae4d6e2ef4f, "999999999999999900000"),
        (0x444b1ae4d6e2ef50, "1e+21"),
        (0x3eb0c6f7a0b5ed8c, "9.999999999999997e-7"),
        (0x3eb0c6f7a0b5ed8d, "0.000001"),
        (0x41b3de4355555553, "333333333.3333332"),
        (0x41b3de4355555554, "333333333.33333325"),
        (0x41b3de4355555555, "333333333.3333333"),
        (0x41b3de4355555556, "333333333.3333334"),
        (0x41b3de4355555557, "333333333.33333343"),
        (0xbecbf647612f3696, "-0.0000033333333333333333"),
        (0x43143ff3c1cb0959, "1424953923781206.2"),
    ] {
        let text = f64::from_bits(bits).to_string();
        assert_eq!(canonicalize(text.as_bytes()).unwrap(), expected.as_bytes());
    }
    for bits in [0x7fffffffffffffff, 0x7ff0000000000000] {
        assert!(canonicalize(f64::from_bits(bits).to_string().as_bytes()).is_err());
    }
}

#[test]
fn rfc_examples_and_literal_names() {
    for (input, expected) in [
        (
            r#"{"numbers":[333333333.33333329,1E30,4.50,2e-3,0.000000000000000000000000001],"string":"\u20ac$\u000F\nA'B\"\\\\\"\/","literals":[null,true,false]}"#,
            r#"{"literals":[null,true,false],"numbers":[333333333.3333333,1e+30,4.5,0.002,1e-27],"string":"€$\u000f\nA'B\"\\\\\"/"}"#,
        ),
        (
            r#"[{"\u20ac":1,"\r":2,"\ufb33":3,"1":4,"\ud83d\ude00":5,"\u0080":6,"\u00f6":7}]"#,
            "[{\"\\r\":2,\"1\":4,\"\u{80}\":6,\"ö\":7,\"€\":1,\"😀\":5,\"דּ\":3}]",
        ),
        (
            r#"{"$serde_json::private::RawValue":"true","$serde_json::private::Number":"123"}"#,
            r#"{"$serde_json::private::Number":"123","$serde_json::private::RawValue":"true"}"#,
        ),
        (
            " [9007199254740993, -0,1e-400, 1e21, 1e-7] ",
            "[9007199254740992,0,0,1e+21,1e-7]",
        ),
    ] {
        let bytes = canonicalize(input.as_bytes()).unwrap_or_else(|e| panic!("{input} {e}"));
        assert_eq!(bytes, expected.as_bytes());
        assert_eq!(canonicalize(&bytes).unwrap(), bytes);
    }
}

#[test]
fn invalid_inputs() {
    for input in [
        "",
        "1 2",
        "NaN",
        "inf",
        "1e400",
        "+1",
        ".5",
        "1.",
        "01",
        "[1,]",
        r#""\ud800""#,
        r#"{"a":1,"\u0061":2}"#,
        r#"[{"q":null,"q":false}]"#,
    ] {
        assert!(canonicalize(input.as_bytes()).is_err(), "{input}");
    }
    assert!(canonicalize(&[b'"', 255, b'"']).is_err());
    for (l, r) in [("[", "]"), ("{\"x\":", "}"), ("[{\"x\":", "}]")] {
        let s = format!("{}1{}", l.repeat(64 / r.len()), r.repeat(64 / r.len()));
        assert_eq!(canonicalize(s.as_bytes()).unwrap(), s.as_bytes());
        assert_eq!(
            canonicalize(format!("[{s}]").as_bytes()),
            Err(CanonicalError::Depth)
        );
    }
}

#[test]
fn finite_numbers_round_trip() {
    let mut seed = 0xb7a6919a13212345_u64;
    for _ in 0..1_010_000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let n = f64::from_bits(seed);
        if n.is_finite() {
            let out = canonicalize(format!("{n:e}").as_bytes()).unwrap();
            assert_eq!(
                std::str::from_utf8(&out).unwrap().parse::<f64>().unwrap(),
                n
            );
        }
    }
}
