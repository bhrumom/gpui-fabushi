//! Official `bluesky-social/atproto-interop-tests` (`056e5741`) syntax conformance tests (`BSKY-F01`),
//! plus DID Document lookup, bidirectional Handle resolution, NsidPattern globs, and TidGenerator concurrency.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::thread;

use atproto_core::{
    AtIdentifier, AtUri, AtprotoError, Datetime, Did, DidDocument, Handle, HandleResolutionError,
    HandleResolutionMethod, INVALID_HANDLE, Language, Nsid, NsidPattern, RecordKey,
    ServiceEndpoint, Tid, TidGenerator, VerificationMethod, parse_dns_txt_did,
    parse_https_well_known_did, resolve_handle_candidates, verify_handle_did_bidirectional,
};

#[test]
fn did_syntax_interop_vectors() {
    let long_valid = format!("did:method:{}", "v".repeat(241));
    let valid: Vec<&str> = vec![
        "did:method:val",
        "did:method:VAL",
        "did:method:val123",
        "did:method:123",
        "did:method:val-two",
        "did:method:val_two",
        "did:method:val.two",
        "did:method:val:two",
        "did:method:val%BB",
        &long_valid,
        "did:m:v",
        "did:method::::val",
        "did:method:-",
        "did:method:-:_:.:%ab",
        "did:method:.",
        "did:method:_",
        "did:method::.",
        "did:onion:2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid",
        "did:example:123456789abcdefghi",
        "did:plc:7iza6de2dwap2sbkpav7c6c6",
        "did:web:example.com",
        "did:web:localhost%3A1234",
        "did:key:zQ3shZc2QzApp2oymGvQbzP8eKheVshBHbU4ZYjeXqwSKEn6N",
        "did:ethr:0xb9c5714089478a327f09197987f16f9e5d936e8a",
    ];
    for v in valid {
        let parsed = Did::parse(v).unwrap_or_else(|e| panic!("expected valid DID '{v}': {e}"));
        assert_eq!(parsed.as_str(), v, "lossless storage violated for '{v}'");
    }

    let overlong = format!("did:method:{}", "v".repeat(2492));
    let invalid: Vec<&str> = vec![
        "did",
        "didmethodval",
        "method:did:val",
        "did:method:",
        "didmethod:val",
        "did:methodval)",
        ":did:method:val",
        "did.method.val",
        "did:method:val:",
        "did:method:val%",
        "DID:method:val",
        "did:METHOD:val",
        "did:m123:val",
        "did:method:val/two",
        "did:method:val?two",
        "did:method:val#two",
        &overlong,
        "",
    ];
    for inv in invalid {
        assert!(Did::parse(inv).is_err(), "expected invalid DID '{inv}'");
    }

    // Blessed did:plc & did:web validation
    let plc_ok = Did::parse("did:plc:7iza6de2dwap2sbkpav7c6c6").unwrap();
    assert!(plc_ok.is_valid_plc());
    assert!(plc_ok.validate_blessed(false).is_ok());

    let plc_short = Did::parse("did:plc:asdf123").unwrap();
    assert!(!plc_short.is_valid_plc());
    assert!(plc_short.validate_blessed(false).is_err());

    let web_ok = Did::parse("did:web:Example.COM").unwrap();
    assert!(web_ok.is_valid_web(false));
    assert_eq!(
        web_ok.web_resolution_url(false).unwrap(),
        "https://example.com/.well-known/did.json"
    );

    let web_path = Did::parse("did:web:example.com:user:alice").unwrap();
    assert!(!web_path.is_valid_web(true));

    let web_local = Did::parse("did:web:localhost%3A1234").unwrap();
    assert!(!web_local.is_valid_web(false));
    assert!(web_local.is_valid_web(true));
    assert_eq!(
        web_local.web_resolution_url(true).unwrap(),
        "http://localhost:1234/.well-known/did.json"
    );
}

#[test]
fn handle_syntax_interop_vectors() {
    let max_253 = format!("shoooort{}.test", ".loooooooooooooooooooooooooong".repeat(8));
    assert_eq!(max_253.len(), 253);
    let max_label_63 = format!("short.{}.test", "o".repeat(63));
    let valid: Vec<&str> = vec![
        "A.ISI.EDU",
        "XX.LCS.MIT.EDU",
        "SRI-NIC.ARPA",
        "john.test",
        "jan.test",
        "a234567890123456789.test",
        "john2.test",
        "john-john.test",
        "john.bsky.app",
        "jo.hn",
        "a.co",
        "a.org",
        "joh.n",
        "j0.h0",
        "jaymome-johnber123456.test",
        "jay.mome-johnber123456.test",
        "john.test.bsky.app",
        &max_253,
        &max_label_63,
        "john.t",
        "laptop.local",
        "laptop.arpa",
        "xn--ls8h.test",
        "xn--bcher-kva.tld",
        "xn--3jk.com",
        "xn--w3d.com",
        "xn--vqb.com",
        "xn--ppd.com",
        "xn--cs9a.com",
        "xn--8r9a.com",
        "xn--cfd.com",
        "xn--5jk.com",
        "xn--2lb.com",
        "expyuzz4wqqyqhjn.onion",
        "friend.expyuzz4wqqyqhjn.onion",
        "g2zyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
        "friend.g2zyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
        "2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
        "friend.2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
        "12345.test",
        "8.cn",
        "4chan.org",
        "4chan.o-g",
        "blah.4chan.org",
        "thing.a01",
        "120.0.0.1.com",
        "0john.test",
        "9sta--ck.com",
        "99stack.com",
        "0ohn.test",
        "john.t--t",
        "thing.0aa.thing",
        "stack.com",
        "sta-ck.com",
        "sta---ck.com",
        "sta--ck9.com",
        "stack99.com",
        "sta99ck.com",
        "google.com.uk",
        "google.co.in",
        "google.com",
        "maselkowski.pl",
        "m.maselkowski.pl",
        "xn--masekowski-d0b.pl",
        "xn--fiqa61au8b7zsevnm8ak20mc4a87e.xn--fiqs8s",
        "xn--stackoverflow.com",
        "stackoverflow.xn--com",
        "stackoverflow.co.uk",
    ];
    for v in valid {
        let h = Handle::parse(v).unwrap_or_else(|e| panic!("expected valid handle '{v}': {e}"));
        assert_eq!(h.as_str(), v);
        assert_eq!(h, h.normalize());
    }

    // Verify case-insensitive Eq & Hash
    let upper = Handle::parse("Alice.BSKY.Social").unwrap();
    let lower = Handle::parse("alice.bsky.social").unwrap();
    assert_eq!(upper, lower);
    let mut map = HashMap::new();
    map.insert(upper.clone(), 42);
    assert_eq!(map.get(&lower), Some(&42));
    assert_eq!(upper.as_str(), "Alice.BSKY.Social");
    assert_eq!(upper.normalized_str(), "alice.bsky.social");

    let over_253 = format!("shoooort{}.test", ".loooooooooooooooooooooooooong".repeat(9));
    let label_64 = format!("short.{}.test", "o".repeat(64));
    let invalid: Vec<&str> = vec![
        "did:thing.test",
        "did:thing",
        "john-.test",
        "john.0",
        "john.-",
        "xn--bcher-.tld",
        "john..test",
        "jo_hn.test",
        "-john.test",
        ".john.test",
        "jo!hn.test",
        "jo%hn.test",
        "jo&hn.test",
        "jo@hn.test",
        "jo*hn.test",
        "jo|hn.test",
        "jo:hn.test",
        "jo/hn.test",
        "john💩.test",
        "bücher.test",
        "john .test",
        "john.test.",
        "john",
        "john.",
        ".john",
        " john.test",
        "john.test ",
        "joh-.test",
        "john.-est",
        "john.tes-",
        &over_253,
        &label_64,
        "org",
        "ai",
        "gg",
        "io",
        "cn.8",
        "thing.0aa",
        "127.0.0.1",
        "192.168.0.142",
        "fe80::7325:8a97:c100:94b",
        "2600:3c03::f03c:9100:feb0:af1f",
        "-notvalid.at-all",
        "-thing.com",
        "www.masełkowski.pl.com",
        "",
    ];
    for inv in invalid {
        assert!(Handle::parse(inv).is_err(), "expected invalid handle '{inv}'");
    }

    // Disallowed TLDs and .test dev toggle
    for disallowed in [
        "a.alt",
        "a.arpa",
        "a.example",
        "a.internal",
        "handle.invalid",
        "a.local",
        "a.localhost",
        "a.onion",
    ] {
        let h = Handle::parse(disallowed).unwrap();
        assert!(h.is_disallowed_tld());
        assert!(!h.is_resolvable(false));
        assert!(!h.is_resolvable(true));
    }
    let test_h = Handle::parse("alice.test").unwrap();
    assert!(!test_h.is_disallowed_tld());
    assert!(!test_h.is_resolvable(false));
    assert!(test_h.is_resolvable(true));
}

#[test]
fn atidentifier_nsid_tid_rkey_interop_vectors() {
    // AtIdentifier (11 valid / 22 invalid)
    for v in [
        "XX.LCS.MIT.EDU",
        "john.test",
        "jan.test",
        "a234567890123456789.test",
        "john2.test",
        "john-john.test",
        "did:method:val",
        "did:method:VAL",
        "did:method:val123",
        "did:method:123",
        "did:method:val-two",
    ] {
        let id = AtIdentifier::parse(v).unwrap_or_else(|e| panic!("valid AtIdentifier '{v}': {e}"));
        assert_eq!(id.as_str(), v);
    }
    for inv in [
        "did:thing.test",
        "did:thing",
        "john-.test",
        "john.0",
        "john.-",
        "xn--bcher-.tld",
        "john..test",
        "jo_hn.test",
        "did",
        "didmethodval",
        "method:did:val",
        "did:method:",
        "didmethod:val",
        "did:methodval)",
        ":did:method:val",
        "did:method:val:",
        "did:method:val%",
        "DID:method:val",
        "email@example.com",
        "@handle@example.com",
        "@handle",
        "blah",
    ] {
        assert!(
            AtIdentifier::parse(inv).is_err(),
            "expected invalid AtIdentifier '{inv}'"
        );
    }

    // NSID (25 valid / 27 invalid) — including 287B total with 283B authority!
    let mid_63 = format!("com.{}.foo", "o".repeat(63));
    let end_63 = format!("com.example.{}", "o".repeat(63));
    let auth_283 = format!("com.{}foo", "middle.".repeat(40));
    assert_eq!(auth_283.len(), 287);
    let valid_nsids: Vec<&str> = vec![
        &mid_63,
        &end_63,
        &auth_283,
        "com.example.fooBar",
        "com.example.fooBarV2",
        "net.users.bob.ping",
        "a.b.c",
        "m.xn--masekowski-d0b.pl",
        "one.two.three",
        "one.two.three.four-and.FiVe",
        "one.2.three",
        "a-0.b-1.c",
        "a0.b1.cc",
        "cn.8.lex.stuff",
        "test.12345.record",
        "a01.thing.record",
        "a.0.c",
        "xn--fiqs8s.xn--fiqa61au8b7zsevnm8ak20mc4a87e.record.two",
        "a0.b1.c3",
        "com.example.f00",
        "onion.expyuzz4wqqyqhjn.spec.getThing",
        "onion.g2zyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.lex.deleteThing",
        "org.4chan.lex.getThing",
        "onion.2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.lex.deleteThing",
    ];
    for v in valid_nsids {
        let nsid = Nsid::parse(v).unwrap_or_else(|e| panic!("valid NSID '{v}': {e}"));
        assert_eq!(nsid.as_str(), v);
    }
    let mixed = Nsid::parse("io.NsId.someFunc").unwrap();
    assert_eq!(mixed.authority(), "nsid.io");
    assert_eq!(mixed.name(), "someFunc");
    assert_eq!(mixed.normalize().as_str(), "io.nsid.someFunc");

    let mid_64 = format!("com.{}.foo", "o".repeat(64));
    let end_64 = format!("com.example.{}", "o".repeat(64));
    let over_317 = format!("com.{}foo", "middle.".repeat(50));
    let invalid_nsids: Vec<&str> = vec![
        &mid_64,
        &end_64,
        &over_317,
        "com.example.foo.*",
        "com.example.foo.blah*",
        "com.example.foo.*blah",
        "com.exa💩ple.thing",
        "a-0.b-1.c-3",
        "a-0.b-1.c-o",
        "1.0.0.127.record",
        "0two.example.foo",
        "example.com",
        "com.example",
        "a.",
        ".one.two.three",
        "one.two.three ",
        "one.two..three",
        "one .two.three",
        " one.two.three",
        "com.atproto.feed.p@st",
        "com.atproto.feed.p_st",
        "com.atproto.feed.p*st",
        "com.atproto.feed.po#t",
        "com.atproto.feed.p!ot",
        "com.example-.foo",
        "com.example.fooBar.2",
    ];
    for inv in invalid_nsids {
        assert!(Nsid::parse(inv).is_err(), "expected invalid NSID '{inv}'");
    }

    // NsidPattern Jetstream globs
    let glob = NsidPattern::parse("app.bsky.feed.*").unwrap();
    assert!(glob.matches(&Nsid::parse("app.bsky.feed.post").unwrap()));
    assert!(glob.matches(&Nsid::parse("app.bsky.feed.like").unwrap()));
    assert!(!glob.matches(&Nsid::parse("app.bsky.graph.follow").unwrap()));
    assert!(NsidPattern::parse("app.bsky.graph.fo*").is_err());
    assert!(NsidPattern::parse("*").is_err());
    assert!(NsidPattern::parse(".*").is_err());
    assert!(NsidPattern::parse("app.*.post").is_err());

    // TID (4 valid / 9 invalid)
    for v in ["3jzfcijpj2z2a", "7777777777777", "3zzzzzzzzzzzz", "2222222222222"] {
        let t = Tid::parse(v).unwrap_or_else(|e| panic!("valid TID '{v}': {e}"));
        assert_eq!(Tid::from_u64(t.to_u64()), t);
    }
    assert_eq!(Tid::zero().as_str(), "2222222222222");
    assert_eq!(Tid::zero().to_u64(), 0);
    for inv in [
        "3jzfcijpj2z21",
        "0000000000000",
        "3JZFCIJPJ2Z2A",
        "3jzfcijpj2z2aa",
        "3jzfcijpj2z2",
        "222",
        "3jzf-cij-pj2z-2a",
        "zzzzzzzzzzzzz",
        "kjzfcijpj2z2a",
    ] {
        assert!(Tid::parse(inv).is_err(), "expected invalid TID '{inv}'");
    }

    // RecordKey (16 valid / 12 invalid)
    let rk_512 = "o".repeat(512);
    for v in [
        "self",
        "example.com",
        "~1.2-3_",
        "dHJ1ZQ",
        "_",
        "literal:self",
        "pre:fix",
        ":",
        "-",
        "~",
        "...",
        "self.",
        "lang:",
        ":lang",
        rk_512.as_str(),
    ] {
        assert!(RecordKey::parse(v).is_ok(), "expected valid rkey '{v}'");
    }
    let rk_513 = "o".repeat(513);
    for inv in [
        "alpha/beta",
        ".",
        "..",
        "#extra",
        "@handle",
        "any space",
        "any+space",
        "number[3]",
        "number(3)",
        "\"quote\"",
        "dHJ1ZQ==",
        rk_513.as_str(),
        "",
    ] {
        assert!(RecordKey::parse(inv).is_err(), "expected invalid rkey '{inv}'");
    }
}

#[test]
fn aturi_datetime_language_interop_vectors() {
    // AT-URI valid (23)
    let rk_512_uri = format!("at://did:plc:asdf123/com.atproto.feed.post/{}", "o".repeat(512));
    for v in [
        "at://did:plc:asdf123",
        "at://user.bsky.social",
        "at://did:plc:asdf123/com.atproto.feed.post",
        "at://did:plc:asdf123/com.atproto.feed.post/record",
        rk_512_uri.as_str(),
        "at://did:plc:asdf123/com.atproto.feed.post/asdf123",
        "at://did:plc:asdf123/com.atproto.feed.post/a",
        "at://did:plc:asdf123/com.atproto.feed.post/asdf-123",
        "at://did:abc:123",
        "at://did:abc:123/io.nsid.someFunc/record-key",
        "at://did:abc:123/io.nsid.someFunc/self.",
        "at://did:abc:123/io.nsid.someFunc/lang:",
        "at://did:abc:123/io.nsid.someFunc/:",
        "at://did:abc:123/io.nsid.someFunc/-",
        "at://did:abc:123/io.nsid.someFunc/_",
        "at://did:abc:123/io.nsid.someFunc/~",
        "at://did:abc:123/io.nsid.someFunc/...",
        "at://did:plc:asdf123/com.atproto.feed.postV2",
    ] {
        let parsed = AtUri::parse(v).unwrap_or_else(|e| panic!("expected valid AT-URI '{v}': {e}"));
        assert_eq!(parsed.as_str(), v);
    }

    // AT-URI invalid (72+ official vectors)
    let over_8192 = format!(
        "at://did:plc:asdf123/com.atproto.feed.post/{}",
        "o".repeat(8200)
    );
    for inv in [
        "a://did:plc:asdf123",
        "at//did:plc:asdf123",
        "at:/a/did:plc:asdf123",
        "at:/did:plc:asdf123",
        "AT://did:plc:asdf123",
        "http://did:plc:asdf123",
        "://did:plc:asdf123",
        "at:did:plc:asdf123",
        "at:///did:plc:asdf123",
        "at://:/did:plc:asdf123",
        "at:/ /did:plc:asdf123",
        "at://did:plc:asdf123 ",
        "at://did:plc:asdf123/ ",
        " at://did:plc:asdf123",
        "at://did:plc:asdf123/com.atproto.feed.post ",
        "at://did:plc:asdf123/com.atproto.feed.post# ",
        "at://did:plc:asdf123/com.atproto.feed.post#/ ",
        "at://did:plc:asdf123/com.atproto.feed.post#/frag ",
        "at://did:plc:asdf123/com.atproto.feed.post#fr ag",
        "//did:plc:asdf123",
        "at://name",
        "at://name.0",
        "at://diD:plc:asdf123",
        "at://did:plc:asdf123/com.atproto.feed.p@st",
        "at://did:plc:asdf123/com.atproto.feed.p$st",
        "at://did:plc:asdf123/com.atproto.feed.p%st",
        "at://did:plc:asdf123/com.atproto.feed.p&st",
        "at://did:plc:asdf123/com.atproto.feed.p()t",
        "at://did:plc:asdf123/com.atproto.feed_post",
        "at://did:plc:asdf123/-com.atproto.feed.post",
        "at://did:plc:asdf@123/com.atproto.feed.post",
        "at://DID:plc:asdf123",
        "at://user.bsky.123",
        "at://bsky",
        "at://did:plc:",
        "at://frag",
        over_8192.as_str(),
        "at://user.bsky.social//",
        "at://user.bsky.social//com.atproto.feed.post",
        "at://user.bsky.social/com.atproto.feed.post//",
        "at://did:plc:asdf123/com.atproto.feed.post/asdf123/more/more',",
        "at://did:plc:asdf123/short/stuff",
        "at://did:plc:asdf123/12345",
        "at://did:plc:asdf123/",
        "at://user.bsky.social/",
        "at://did:plc:asdf123/com.atproto.feed.post/",
        "at://did:plc:asdf123/com.atproto.feed.post/record/",
        "at://did:plc:asdf123/com.atproto.feed.post/record/#/frag",
        "at://did:plc:asdf123/com.atproto.feed.post/asdf123/asdf",
        "at://did:plc:asdf123#",
        "at://did:plc:asdf123##",
        "#at://did:plc:asdf123",
        "at://did:plc:asdf123#/asdf#/asdf",
        "at://did:plc:asdf123/com.atproto.feed.post/%23",
        "at://did:plc:asdf123/com.atproto.feed.post/$@!*)(:,;~.sdf123",
        "at://did:plc:asdf123/com.atproto.feed.post/~'sdf123\")",
        "at://did:plc:asdf123/com.atproto.feed.post/$",
        "at://did:plc:asdf123/com.atproto.feed.post/@",
        "at://did:plc:asdf123/com.atproto.feed.post/!",
        "at://did:plc:asdf123/com.atproto.feed.post/*",
        "at://did:plc:asdf123/com.atproto.feed.post/(",
        "at://did:plc:asdf123/com.atproto.feed.post/,",
        "at://did:plc:asdf123/com.atproto.feed.post/;",
        "at://did:plc:asdf123/com.atproto.feed.post/abc%30123",
        "at://did:plc:asdf123/com.atproto.feed.post/%30",
        "at://did:plc:asdf123/com.atproto.feed.post/%3",
        "at://did:plc:asdf123/com.atproto.feed.post/%",
        "at://did:plc:asdf123/com.atproto.feed.post/%zz",
        "at://did:plc:asdf123/com.atproto.feed.post/%%%",
        "at://did:plc:asdf123/com.atproto.feed.post/.",
        "at://did:plc:asdf123/com.atproto.feed.post/..",
        "at://did:plc:asdf123/com.atproto.feed.post/abc?foo=bar",
    ] {
        assert!(AtUri::parse(inv).is_err(), "expected invalid AT-URI '{inv}'");
    }

    // Datetime valid (35 official vectors)
    let mut valid_dts: Vec<String> = vec![
        "1985-04-12T23:20:50.123Z",
        "1985-04-12T23:20:50.000Z",
        "2000-01-01T00:00:00.000Z",
        "1985-04-12T23:20:50.123456Z",
        "1985-04-12T23:20:50.120Z",
        "1985-04-12T23:20:50.120000Z",
        "1985-04-12T23:20:50.1235678912345Z",
        "1985-04-12T23:20:50.100Z",
        "1985-04-12T23:20:50Z",
        "1985-04-12T23:20:50.0Z",
        "1985-04-12T23:20:50.123+00:00",
        "1985-04-12T23:20:50.123-07:00",
        "1985-04-12T23:20:50.123+07:00",
        "1985-04-12T23:20:50.123+01:45",
        "0985-04-12T23:20:50.123-07:00",
        "0123-01-01T00:00:00.000Z",
        "0000-01-01T00:00:00.000Z",
        "0001-01-01T00:00:00.000Z",
        "0010-12-31T23:00:00.000Z",
        "1000-12-31T23:00:00.000Z",
        "1900-12-31T23:00:00.000Z",
        "3001-12-31T23:00:00.000Z",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let frac_seq = "123456789012";
    for n in 1..=12 {
        valid_dts.push(format!("1985-04-12T23:20:50.{}Z", &frac_seq[..n]));
    }
    for v in &valid_dts {
        let dt = Datetime::parse(v).unwrap_or_else(|e| panic!("expected valid datetime '{v}': {e}"));
        assert_eq!(dt.as_str(), v);
    }

    // Datetime syntax_invalid + parse_invalid + UTC overflow (53 vectors)
    for inv in [
        "1985-04-12T23:20:50.123z",
        "01985-04-12T23:20:50.123Z",
        "985-04-12T23:20:50.123Z",
        "1985-04-12T23:20:50.Z",
        "1985-04-32T23;20:50.123Z",
        "1985—04-32T23;20:50.123Z",
        "1985–04-32T23;20:50.123Z",
        " 1985-04-12T23:20:50.123Z",
        "1985-04-12T23:20:50.123Z ",
        "1985-04-12T 23:20:50.123Z",
        "1985-4-12T23:20:50.123Z",
        "1985-04-2T23:20:50.123Z",
        "1985-04-12T3:20:50.123Z",
        "1985-04-12T23:0:50.123Z",
        "1985-04-12T23:20:5.123Z",
        "1985-004-12T23:20:50.123Z",
        "1985-04-012T23:20:50.123Z",
        "1985-04-12T023:20:50.123Z",
        "1985-04-12T23:020:50.123Z",
        "1985-04-12T23:20:050.123Z",
        "1985-04-12t23:20:50.123Z",
        "1985-04-12T23:20:50.123-00:00",
        "1985-04-12_23:20:50.123Z",
        "1985-04-12 23:20:50.123Z",
        "1985-04-274T23:20:50.123Z",
        "1985-04-12T23:20:50.123",
        "1985-04-12T23:20:50",
        "1985-04-12",
        "1985-04-12T23:20Z",
        "1985-04-12T23:20:5Z",
        "+001985-04-12T23:20:50.123Z",
        "23:20:50.123Z",
        "1985-04-12T23:20:50.123+00",
        "1985-04-12T23:20:50.123+00:0",
        "1985-04-12T23:20:50.123+0:00",
        "1985-04-12T23:20:50.123+0000",
        "1985-04-12T23:20:50.123+",
        "1985-04-12T23:20:50.123-",
        "-000001-12-31T23:00:00.000Z",
        "1985-00-12T23:20:50.123Z",
        "1985-04-00T23:20:50.123Z",
        "1985-13-12T23:20:50.123Z",
        "1985-04-12T25:20:50.123Z",
        "1985-04-12T23:99:50.123Z",
        "1985-04-12T23:20:61.123Z",
        "0000-01-01T00:00:00+01:00",
        "9999-12-31T23:59:00-00:01",
    ] {
        assert!(Datetime::parse(inv).is_err(), "expected invalid datetime '{inv}'");
    }

    // Language valid (18) & invalid (7 syntax + 4 parse)
    for v in [
        "ja",
        "ban",
        "pt-BR",
        "hy-Latn-IT-arevela",
        "en-GB",
        "zh-Hant",
        "sgn-BE-NL",
        "es-419",
        "en-GB-boont-r-extended-sequence-x-private",
        "zh-hakka",
        "i-default",
        "i-navajo",
        "de-CH-1901",
        "qaa-Qaaa-QM-x-southern",
        "X-fr-CH",
        "de-X-foo",
        "sl-rozaj-biske",
        "en-u-co-phonebk-t-en-US",
    ] {
        assert!(Language::parse(v).is_ok(), "expected valid language '{v}'");
    }
    for inv in [
        "jaja",
        ".",
        "123",
        "JA",
        "j",
        "ja-",
        "a-DE",
        "de-DE-1901-1901",
        "en-rozaj-ROZAJ",
        "en-a-foo-a-bar",
        "en-u-co-phonebk-U-ca-buddhist",
    ] {
        assert!(Language::parse(inv).is_err(), "expected invalid language '{inv}'");
    }
}

#[test]
fn did_document_and_bidirectional_handle_resolution_and_tid_concurrency() {
    let did = Did::parse("did:plc:7iza6de2dwap2sbkpav7c6c6").unwrap();
    let other_did = Did::parse("did:plc:aaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    let doc = DidDocument {
        context: vec!["https://www.w3.org/ns/did/v1".to_owned()],
        id: did.clone(),
        also_known_as: vec![
            "https://alice.example.org".to_owned(),
            "at://Alice.Bsky.Social".to_owned(),
            "at://secondary.bsky.social".to_owned(),
        ],
        verification_method: vec![
            VerificationMethod {
                id: format!("{did}#atproto"),
                key_type: "Multikey".to_owned(),
                controller: did.as_str().to_owned(),
                public_key_multibase: Some(
                    "zQ3shZc2QzApp2oymGvQbzP8eKheVshBHbU4ZYjeXqwSKEn6N".to_owned(),
                ),
            },
            VerificationMethod {
                id: "#atproto_label".to_owned(),
                key_type: "Multikey".to_owned(),
                controller: other_did.as_str().to_owned(), // wrong controller -> ignored!
                public_key_multibase: Some(
                    "zQ3shokFTS3brHcDQrn82RUDfCZESWL1ZdCEJwekUDPQiYBme".to_owned(),
                ),
            },
        ],
        service: vec![
            ServiceEndpoint {
                id: "#atproto_pds".to_owned(),
                service_type: "AtprotoPersonalDataServer".to_owned(),
                service_endpoint: "https://pds.example.com".to_owned(),
            },
            ServiceEndpoint {
                id: format!("{did}#bsky_appview"),
                service_type: "BskyAppView".to_owned(),
                service_endpoint: "https://api.bsky.app".to_owned(),
            },
            ServiceEndpoint {
                id: "#bsky_fg".to_owned(),
                service_type: "BskyFeedGenerator".to_owned(),
                service_endpoint: "https://fg.example.com".to_owned(),
            },
            ServiceEndpoint {
                id: "#atproto_labeler".to_owned(),
                service_type: "AtprotoLabeler".to_owned(),
                service_endpoint: "https://mod.example.com".to_owned(),
            },
        ],
    };

    assert!(doc.atproto_signing_key().is_some());
    // Must NEVER fall back to #atproto AND must ignore mismatched controller!
    assert!(doc.atproto_label_key().is_none());
    assert_eq!(doc.pds_endpoint(), Some("https://pds.example.com"));
    assert_eq!(doc.appview_endpoint(), Some("https://api.bsky.app"));
    assert_eq!(doc.feedgen_endpoint(), Some("https://fg.example.com"));
    assert_eq!(doc.labeler_endpoint(), Some("https://mod.example.com"));

    let alice = Handle::parse("alice.bsky.social").unwrap();
    let secondary = Handle::parse("secondary.bsky.social").unwrap();
    assert!(doc.has_also_known_as_handle(&alice));
    assert!(!doc.has_also_known_as_handle(&secondary));

    // DNS TXT precedence over HTTPS & conflicting TXT rejection
    let txt_records = ["v=spf1 include:_spf.example.com ~all", &format!("did={did}")];
    assert_eq!(parse_dns_txt_did(&txt_records).unwrap(), Some(did.clone()));
    assert_eq!(
        parse_https_well_known_did(&format!("  {other_did}\n")).unwrap(),
        other_did
    );
    assert!(parse_https_well_known_did(&format!("did={did}")).is_err());

    let outcome = resolve_handle_candidates(Some(&txt_records), Some(other_did.as_str())).unwrap();
    assert_eq!(outcome.did, did);
    assert_eq!(outcome.method, HandleResolutionMethod::DnsTxt);
    assert!(outcome.conflicted_with_https);

    // Conflicting multiple DNS TXT records MUST fail without falling back to HTTPS!
    let conflicting = [format!("did={did}"), format!("did={other_did}")];
    assert_eq!(
        resolve_handle_candidates(Some(&conflicting), Some(did.as_str())),
        Err(AtprotoError::HandleResolution(
            HandleResolutionError::ConflictingDnsTxtRecords
        ))
    );

    // Bidirectional check success vs fallback to handle.invalid
    assert_eq!(
        verify_handle_did_bidirectional(&alice, Some(&did), &doc, false).as_str(),
        "alice.bsky.social"
    );
    assert_eq!(
        verify_handle_did_bidirectional(&alice, Some(&other_did), &doc, false).as_str(),
        INVALID_HANDLE
    );
    assert_eq!(
        verify_handle_did_bidirectional(&secondary, Some(&did), &doc, false).as_str(),
        INVALID_HANDLE
    );

    // Thread-safe strict monotonic TidGenerator under contention + backwards clock jump
    let generator = Arc::new(TidGenerator::with_clock_id(42));
    let t1 = generator.next_tid_at(1_700_000_000_000_000);
    let t2 = generator.next_tid_at(1_600_000_000_000_000); // backwards clock!
    assert!(t2 > t1);
    assert_eq!(t1.clock_id(), 42);

    let mut handles = Vec::new();
    for _ in 0..4 {
        let g = Arc::clone(&generator);
        handles.push(thread::spawn(move || {
            let mut batch = Vec::with_capacity(250);
            for _ in 0..250 {
                batch.push(g.next_tid());
            }
            for pair in batch.windows(2) {
                assert!(pair[1] > pair[0], "thread-local TID non-monotonic");
            }
            batch
        }));
    }
    let mut all_tids = HashSet::new();
    for h in handles {
        for tid in h.join().unwrap() {
            assert!(all_tids.insert(tid), "duplicate TID generated under contention");
        }
    }
    assert_eq!(all_tids.len(), 1000);
}

#[test]
fn handle_verify_bidirectional_method_and_dev_localhost_edge_cases() {
    let did = Did::parse("did:plc:7iza6de2dwap2sbkpav7c6c6").unwrap();
    let doc = DidDocument {
        context: vec![],
        id: did.clone(),
        also_known_as: vec!["at://alice.bsky.social".to_owned()],
        verification_method: vec![],
        service: vec![],
    };
    let alice = Handle::parse("Alice.Bsky.Social").unwrap();
    let dns = [format!("did={did}")];
    let ok = alice
        .verify_bidirectional(&doc, Some(&dns), None, false)
        .unwrap();
    assert_eq!(ok.did, did);
    assert_eq!(ok.method, HandleResolutionMethod::DnsTxt);

    let local_h = Handle::parse("alice.local").unwrap();
    assert!(matches!(
        local_h.verify_bidirectional(&doc, Some(&dns), None, true),
        Err(AtprotoError::HandleResolution(HandleResolutionError::DisallowedTld(_)))
    ));

    // Reject leading-zero port in dev did:web
    let leading_zero = Did::parse("did:web:localhost%3A080").unwrap();
    assert!(!leading_zero.is_valid_web(true));
}
