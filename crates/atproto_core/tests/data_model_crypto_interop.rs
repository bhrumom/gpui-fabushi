//! Official `bluesky-social/atproto-interop-tests` (`056e5741`) Data Model, DRISL-CBOR,
//! CIDv1, and Cryptography (`k256` / `p256`) conformance tests (`BSKY-F02` & `BSKY-F03`).

use std::collections::BTreeMap;
use std::str::FromStr;

use atproto_core::cbor::{
    AtBytes, DrislValue, decode_atproto_base64, decode_drisl_all, decode_drisl_stream_item,
    from_atproto_json, from_atproto_json_object, from_drisl_cbor, from_drisl_cbor_serde,
    to_atproto_json, to_drisl_cbor, to_drisl_cbor_serde,
};
use atproto_core::encoding::{hex_decode, hex_encode_lower};
use atproto_core::{AtprotoError, CidCodec, CidV1, KeyCurve, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

mod hex {
    pub fn encode(bytes: impl AsRef<[u8]>) -> String {
        super::hex_encode_lower(bytes.as_ref())
    }
    pub fn decode(s: &str) -> Result<Vec<u8>, String> {
        super::hex_decode(s)
    }
}

#[test]
fn data_model_official_fixtures_roundtrip() {
    let fixtures: [(&str, &str, &str); 3] = [
        (
            r#"{"string":"abc","unicode":"a~öñ©⽘☎𓋓😀👨‍👩‍👧‍👧","integer":123,"bool":true,"null":null,"array":["abc","def","ghi"],"object":{"string":"abc","number":123,"bool":true,"arr":["abc","def","ghi"]}}"#,
            "p2Rib29s9WRudWxs9mVhcnJheYNjYWJjY2RlZmNnaGlmb2JqZWN0pGNhcnKDY2FiY2NkZWZjZ2hpZGJvb2z1Zm51bWJlchh7ZnN0cmluZ2NhYmNmc3RyaW5nY2FiY2dpbnRlZ2VyGHtndW5pY29kZXgvYX7DtsOxwqnivZjimI7wk4uT8J+YgPCfkajigI3wn5Gp4oCN8J+Rp+KAjfCfkac",
            "bafyreiclp443lavogvhj3d2ob2cxbfuscni2k5jk7bebjzg7khl3esabwq",
        ),
        (
            r#"{"a":{"$link":"bafyreidfayvfuwqa7qlnopdjiqrxzs6blmoeu4rujcjtnci5beludirz2a"},"b":{"$bytes":"nFERjvLLiw9qm45JrqH9QTzyC2Lu1Xb4ne6+sBrCzI0"},"c":{"$type":"blob","ref":{"$link":"bafkreiccldh766hwcnuxnf2wh6jgzepf2nlu2lvcllt63eww5p6chi4ity"},"mimeType":"image/jpeg","size":10000}}"#,
            "o2Fh2CpYJQABcRIgZQYqWloA/BbXPGlEI3zLwVscSnI0SJM2iR0JF0GiOdBhYlggnFERjvLLiw9qm45JrqH9QTzyC2Lu1Xb4ne6+sBrCzI1hY6RjcmVm2CpYJQABVRIgQljP/3j2E2l2l1Y/kmyR5dNXTS6iWuftktbr/COjiJ5kc2l6ZRknEGUkdHlwZWRibG9iaG1pbWVUeXBlamltYWdlL2pwZWc",
            "bafyreihldkhcwijkde7gx4rpkkuw7pl6lbyu5gieunyc7ihactn5bkd2nm",
        ),
        (
            r#"{"a":{"b":[{"d":[{"$link":"bafyreidfayvfuwqa7qlnopdjiqrxzs6blmoeu4rujcjtnci5beludirz2a"},{"$link":"bafyreidfayvfuwqa7qlnopdjiqrxzs6blmoeu4rujcjtnci5beludirz2a"}],"e":[{"$bytes":"nFERjvLLiw9qm45JrqH9QTzyC2Lu1Xb4ne6+sBrCzI0"},{"$bytes":"iE+sPoHobU9tSIqGI+309LLCcWQIRmEXwxcoDt19tas"}]}]}}"#,
            "oWFhoWFigaJhZILYKlglAAFxEiBlBipaWgD8Ftc8aUQjfMvBWxxKcjRIkzaJHQkXQaI50NgqWCUAAXESIGUGKlpaAPwW1zxpRCN8y8FbHEpyNEiTNokdCRdBojnQYWWCWCCcURGO8suLD2qbjkmuof1BPPILYu7Vdvid7r6wGsLMjVggiE+sPoHobU9tSIqGI+309LLCcWQIRmEXwxcoDt19tas",
            "bafyreid3imdulnhgeytpf6uk7zahjvrsqlofkmm5b5ub2maw4kqus6jp4i",
        ),
    ];

    for (idx, (json_str, expected_cbor_b64, expected_cid_str)) in fixtures.iter().enumerate() {
        let json_val: JsonValue = serde_json::from_str(json_str).unwrap();
        let drisl = from_atproto_json(&json_val)
            .unwrap_or_else(|e| panic!("fixture {idx} JSON->Drisl failed: {e}"));
        let cbor_bytes = to_drisl_cbor(&drisl)
            .unwrap_or_else(|e| panic!("fixture {idx} Drisl->CBOR failed: {e}"));
        let expected_cbor = decode_atproto_base64(expected_cbor_b64).unwrap();
        assert_eq!(cbor_bytes, expected_cbor, "fixture {idx} CBOR bytes mismatch");

        let cid = CidV1::cid_for_dag_cbor(&cbor_bytes);
        assert_eq!(cid.to_string(), *expected_cid_str, "fixture {idx} CID mismatch");

        let decoded = from_drisl_cbor(&cbor_bytes)
            .unwrap_or_else(|e| panic!("fixture {idx} CBOR->Drisl failed: {e}"));
        assert_eq!(decoded, drisl, "fixture {idx} Drisl round-trip mismatch");

        let back_json = to_atproto_json(&decoded);
        assert_eq!(back_json, json_val, "fixture {idx} JSON round-trip mismatch");
    }
}

#[test]
fn data_model_valid_and_invalid_json_vectors() {
    // ALL 5 official data-model-valid.json vectors (including integer-like float 123.0!)
    let valid_cases = [
        r#"{"rcrd":{"$type":"com.example.blah","a":123,"b":"blah"}}"#,
        r#"{"rcrd":{"$type":"com.example.blah","a":123.0,"b":"blah"}}"#,
        r#"{"rcrd":{"$type":"com.example.blah","a":[],"b":{}}}"#,
        r#"{"arr":[1,2,null]}"#,
        r#"{"arr":[[1,2,3],[4,5,6]],"arr2":[null,null,null]}"#,
    ];
    for (idx, raw) in valid_cases.iter().enumerate() {
        let v: JsonValue = serde_json::from_str(raw).unwrap();
        let obj = from_atproto_json_object(&v)
            .unwrap_or_else(|e| panic!("valid case {idx} failed: {e}"));
        if idx == 1 {
            let DrislValue::Map(rcrd) = obj.get("rcrd").unwrap() else {
                panic!("expected rcrd map");
            };
            assert_eq!(rcrd.get("a"), Some(&DrislValue::Integer(123)));
        }
    }

    // ALL 12 official data-model-invalid.json vectors
    let invalid_cases = [
        r#""blah""#,
        r#"{"rcrd":{"$type":"com.example.blah","a":123.456,"b":"blah"}}"#,
        r#"{"rcrd":{"$type":null,"a":123,"b":"blah"}}"#,
        r#"{"rcrd":{"$type":123,"a":123,"b":"blah"}}"#,
        r#"{"rcrd":{"$type":"","a":123,"b":"blah"}}"#,
        r#"{"blb":{"$type":"blob","ref":{"$link":"bafkreiccldh766hwcnuxnf2wh6jgzepf2nlu2lvcllt63eww5p6chi4ity"},"mimeType":"image/jpeg","size":"10000"}}"#,
        r#"{"blb":{"$type":"blob","mimeType":"image/jpeg","size":10000}}"#,
        r#"{"lnk":{"$bytes":[1,2,3]}}"#,
        r#"{"lnk":{"$bytes":"nFERjvLLiw9qm45JrqH9QTzyC2Lu1Xb4ne6+sBrCzI0","other":"blah"}}"#,
        r#"{"lnk":{"$link":1234}}"#,
        r#"{"lnk":{"$link":"."}}"#,
        r#"{"lnk":{"$link":"bafkreiccldh766hwcnuxnf2wh6jgzepf2nlu2lvcllt63eww5p6chi4ity","other":"blah"}}"#,
    ];
    for (idx, raw) in invalid_cases.iter().enumerate() {
        let v: JsonValue = serde_json::from_str(raw).unwrap();
        assert!(
            from_atproto_json_object(&v).is_err(),
            "invalid case {idx} unexpectedly passed: {raw}"
        );
    }

    // $bytes base64 padding: decode indifferent, encode unpadded, reject URL-safe
    let padded = json!({"b": {"$bytes": "SGVsbG8="}});
    let unpadded = json!({"b": {"$bytes": "SGVsbG8"}});
    let d1 = from_atproto_json(&padded).unwrap();
    let d2 = from_atproto_json(&unpadded).unwrap();
    assert_eq!(d1, d2);
    assert_eq!(to_atproto_json(&d1), unpadded);
    assert!(from_atproto_json(&json!({"b": {"$bytes": "ab-cd_ef"}})).is_err());

    // Explicit null vs missing key distinction
    let with_null = from_atproto_json(&json!({"a": null})).unwrap();
    let empty_obj = from_atproto_json(&json!({})).unwrap();
    assert_ne!(with_null, empty_obj);
    assert_eq!(hex::encode(to_drisl_cbor(&with_null).unwrap()), "a16161f6");
    assert_eq!(hex::encode(to_drisl_cbor(&empty_obj).unwrap()), "a0");
}

#[test]
fn drisl_cbor_strict_wire_rejections_and_stream_and_serde() {
    // 1. ALL CBOR floats unconditionally rejected (including 0.0 and 1.0)
    for float_hex in [
        "f97e00",
        "f97c00",
        "f9fc00",
        "f93c00",
        "fa3f800000",
        "fa7ff80000",
        "fb0000000000000000",
        "fb3ff8000000000000",
        "fb7ff8000000000000",
        "fb7ff0000000000000",
        "fbfff0000000000000",
    ] {
        let bytes = hex::decode(float_hex).unwrap();
        assert_eq!(
            from_drisl_cbor(&bytes),
            Err(AtprotoError::FloatsNotAllowed),
            "float {float_hex} must fail with FloatsNotAllowed"
        );
    }

    // 2. Non-minimal ints, indefinite lengths, duplicate keys, unsorted keys, bad tags, DoS lengths
    for bad_hex in [
        "1800",
        "1817",
        "1900ff",
        "1a0000ffff",
        "1b00000000ffffffff",
        "5fff",
        "7fff",
        "9fff",
        "bfff",
        "a3636261720363666f6f0163666f6f02", // duplicate "foo"
        "a262616101616202",                 // {"aa":1,"b":2} unsorted!
        "a10102",                           // integer map key
        "f7",                               // undefined
        "c060",                             // tag 0
        "d9002a582500017112200000000000000000000000000000000000000000000000000000000000000000", // non-minimal tag 42
        "a1646c696e6bd82a582501017012207252523e6591fb8fe553d67ff55a86f84044b46a3e4176e10c58fa529a4aabd5", // bad lead-in 0x01
        "5bffffffffffffffff", // DoS byte length
        "9a7fffffff",         // DoS array length
        "1b8000000000000000", // i64::MAX + 1
        "3b8000000000000000", // i64::MIN - 1
    ] {
        let bytes = hex::decode(bad_hex).unwrap();
        assert!(
            from_drisl_cbor(&bytes).is_err(),
            "malformed/non-canonical CBOR {bad_hex} must fail"
        );
    }

    // 3. i64::MAX and i64::MIN exact round-trip
    for n in [i64::MIN, -1, 0, 23, 24, 255, 256, i64::MAX] {
        let enc = to_drisl_cbor(&DrislValue::Integer(n)).unwrap();
        assert_eq!(from_drisl_cbor(&enc).unwrap(), DrislValue::Integer(n));
    }

    // 4. Trailing bytes rejected in from_drisl_cbor, accepted in stream helpers
    let two_items = hex::decode("a000").unwrap();
    assert_eq!(from_drisl_cbor(&two_items), Err(AtprotoError::TrailingBytes));
    let (first, rem) = decode_drisl_stream_item(&two_items).unwrap();
    assert_eq!(first, DrislValue::Map(BTreeMap::new()));
    assert_eq!(rem, &[0x00]);
    let all = decode_drisl_all(&two_items).unwrap();
    assert_eq!(
        all,
        vec![DrislValue::Map(BTreeMap::new()), DrislValue::Integer(0)]
    );

    // 5. Serde bridge round-trip with Option<CidV1> explicit null & AtBytes
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct SampleWire {
        cid: CidV1,
        prev: Option<CidV1>,
        #[serde(skip_serializing_if = "Option::is_none")]
        opt: Option<String>,
        sig: AtBytes,
    }
    let cid = CidV1::cid_for_dag_cbor(b"test");
    let sample = SampleWire {
        cid,
        prev: None,
        opt: None,
        sig: AtBytes(vec![1, 2, 3, 4]),
    };
    let cbor = to_drisl_cbor_serde(&sample).unwrap();
    let raw_val = from_drisl_cbor(&cbor).unwrap();
    let DrislValue::Map(ref m) = raw_val else {
        panic!("expected map");
    };
    assert_eq!(m.get("prev"), Some(&DrislValue::Null));
    assert!(!m.contains_key("opt"));
    let decoded: SampleWire = from_drisl_cbor_serde(&cbor).unwrap();
    assert_eq!(decoded, sample);

    // Serde float rejection
    assert_eq!(
        to_drisl_cbor_serde(&1.5f64),
        Err(AtprotoError::FloatsNotAllowed)
    );
}

#[test]
fn cid_v1_strict_validation_and_rejections() {
    let raw_cid = CidV1::cid_for_raw(b"hello blob");
    assert_eq!(raw_cid.codec(), CidCodec::Raw);
    assert!(raw_cid.to_string().starts_with("bafkrei"));
    assert_eq!(CidV1::from_str(&raw_cid.to_string()).unwrap(), raw_cid);
    assert!(raw_cid.verify_bytes(b"hello blob"));
    assert!(!raw_cid.verify_bytes(b"tampered"));

    let cbor_cid = CidV1::cid_for_dag_cbor(&[0xA0]);
    assert_eq!(cbor_cid.codec(), CidCodec::DagCbor);
    assert!(cbor_cid.to_string().starts_with("bafyrei"));
    assert_eq!(CidV1::from_bytes(&cbor_cid.to_bytes()).unwrap(), cbor_cid);

    // Reject CIDv0, wrong multibase, uppercase base32, padding, dag-pb (0x70), non-zero trailing pad bits
    let mut bad_pad_chars: Vec<u8> = cbor_cid.to_string().into_bytes();
    // Flip bit 0 of the last base32 char (invalid non-zero trailing pad bit!)
    let last = *bad_pad_chars.last().unwrap();
    *bad_pad_chars.last_mut().unwrap() = if last == b'a' { b'b' } else { b'b' };
    let bad_pad_str = String::from_utf8(bad_pad_chars).unwrap();

    for bad in [
        "QmbWqxBEKC3P8tqsKc98xmWNzrzDtRLMiMPL8wBuTGsMnR",
        "BAFYREICLP443LAVOGVHJ3D2OB2CXBFUSCNI2K5JK7BEBJZG7KHL3ESABWQ",
        "bafyreiclp443lavogvhj3d2ob2cxbfuscni2k5jk7bebjzg7khl3esabwq=",
        "bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi", // dag-pb 0x70
        "zdj7WeZ4crWh3SZyTvV7zS6K3fF8W6L9f4gA1p8qZ8dK5xL2m",
        bad_pad_str.as_str(),
    ] {
        assert!(CidV1::from_str(bad).is_err(), "CID '{bad}' must be rejected");
    }
    // Non-SHA256 hash function (0x13 = SHA-512)
    let mut bad_hash = cbor_cid.to_bytes();
    bad_hash[2] = 0x13;
    assert!(CidV1::from_bytes(&bad_hash).is_err());
}

#[test]
fn crypto_signature_fixtures_and_didkey_interop() {
    let msg = decode_atproto_base64("oWVoZWxsb2V3b3JsZA").unwrap(); // CBOR {"hello":"world"}

    // ALL 6 official crypto/signature-fixtures.json vectors (`056e5741`)
    struct SigFixture {
        curve: KeyCurve,
        did_key: &'static str,
        legacy_mb: &'static str,
        sig_b64: &'static str,
        strict_ok: bool,
        malleable_ok: bool,
    }
    let fixtures = [
        SigFixture {
            curve: KeyCurve::P256,
            did_key: "did:key:zDnaembgSGUhZULN2Caob4HLJPaxBh92N7rtH21TErzqf8HQo",
            legacy_mb: "zxdM8dSstjrpZaRUwBmDvjGXweKuEMVN95A9oJBFjkWMh",
            sig_b64: "2vZNsG3UKvvO/CDlrdvyZRISOFylinBh0Jupc6KcWoJWExHptCfduPleDbG3rko3YZnn9Lw0IjpixVmexJDegg",
            strict_ok: true,
            malleable_ok: true,
        },
        SigFixture {
            curve: KeyCurve::K256,
            did_key: "did:key:zQ3shqwJEJyMBsBXCWyCBpUBMqxcon9oHB7mCvx4sSpMdLJwc",
            legacy_mb: "z25z9DTpsiYYJKGsWmSPJK2NFN8PcJtZig12K59UgW7q5t",
            sig_b64: "5WpdIuEUUfVUYaozsi8G0B3cWO09cgZbIIwg1t2YKdUn/FEznOndsz/qgiYb89zwxYCbB71f7yQK5Lr7NasfoA",
            strict_ok: true,
            malleable_ok: true,
        },
        SigFixture {
            curve: KeyCurve::P256,
            did_key: "did:key:zDnaembgSGUhZULN2Caob4HLJPaxBh92N7rtH21TErzqf8HQo",
            legacy_mb: "zxdM8dSstjrpZaRUwBmDvjGXweKuEMVN95A9oJBFjkWMh",
            sig_b64: "2vZNsG3UKvvO/CDlrdvyZRISOFylinBh0Jupc6KcWoKp7O4VS9giSAah8k5IUbXIW00SuOrjfEqQ9HEkN9JGzw",
            strict_ok: false, // high-S MUST fail strict verify!
            malleable_ok: true,
        },
        SigFixture {
            curve: KeyCurve::K256,
            did_key: "did:key:zQ3shqwJEJyMBsBXCWyCBpUBMqxcon9oHB7mCvx4sSpMdLJwc",
            legacy_mb: "z25z9DTpsiYYJKGsWmSPJK2NFN8PcJtZig12K59UgW7q5t",
            sig_b64: "5WpdIuEUUfVUYaozsi8G0B3cWO09cgZbIIwg1t2YKdXYA67MYxYiTMAVfdnkDCMN9S5B3vHosRe07aORmoshoQ",
            strict_ok: false, // high-S MUST fail strict verify!
            malleable_ok: true,
        },
        SigFixture {
            curve: KeyCurve::P256,
            did_key: "did:key:zDnaeT6hL2RnTdUhAPLij1QBkhYZnmuKyM7puQLW1tkF4Zkt8",
            legacy_mb: "ze8N2PPxnu19hmBQ58t5P3E9Yj6CqakJmTVCaKvf9Byq2",
            sig_b64: "MEQCIFxYelWJ9lNcAVt+jK0y/T+DC/X4ohFZ+m8f9SEItkY1AiACX7eXz5sgtaRrz/SdPR8kprnbHMQVde0T2R8yOTBweA",
            strict_ok: false, // DER rejected
            malleable_ok: false,
        },
        SigFixture {
            curve: KeyCurve::K256,
            did_key: "did:key:zQ3shnriYMXc8wvkbJqfNWh5GXn2bVAeqTC92YuNbek4npqGF",
            legacy_mb: "z22uZXWP8fdHXi4jyx8cCDiBf9qQTsAe6VcycoMQPfcMQX",
            sig_b64: "MEUCIQCWumUqJqOCqInXF7AzhIRg2MhwRz2rWZcOEsOjPmNItgIgXJH7RnqfYY6M0eg33wU0sFYDlprwdOcpRn78Sz5ePgk",
            strict_ok: false, // DER rejected
            malleable_ok: false,
        },
    ];

    for (idx, f) in fixtures.iter().enumerate() {
        let vk_did = VerifyingKey::from_did_key(f.did_key).unwrap();
        let vk_legacy = VerifyingKey::from_legacy_multibase(f.curve, f.legacy_mb).unwrap();
        assert_eq!(vk_did, vk_legacy, "fixture {idx} did:key vs legacy key mismatch");
        assert_eq!(vk_did.to_did_key(), f.did_key);

        let sig = decode_atproto_base64(f.sig_b64).unwrap();
        let strict_res = vk_did.verify(&msg, &sig);
        let mall_res = vk_did.verify_allow_malleable(&msg, &sig);

        assert_eq!(
            strict_res.is_ok(),
            f.strict_ok,
            "fixture {idx} strict verify mismatch: {strict_res:?}"
        );
        if !f.strict_ok && f.malleable_ok {
            assert_eq!(
                strict_res,
                Err(AtprotoError::NonLowSSignature),
                "fixture {idx} high-S must return NonLowSSignature"
            );
        }
        assert_eq!(
            mall_res.is_ok(),
            f.malleable_ok,
            "fixture {idx} malleable verify mismatch: {mall_res:?}"
        );
    }

    // ALL 5 official w3c_didkey_K256.json vectors
    for (priv_hex, expected_did_key) in [
        (
            "9085d2bef69286a6cbb51623c8fa258629945cd55ca705cc4e66700396894e0c",
            "did:key:zQ3shokFTS3brHcDQrn82RUDfCZESWL1ZdCEJwekUDPQiYBme",
        ),
        (
            "f0f4df55a2b3ff13051ea814a8f24ad00f2e469af73c363ac7e9fb999a9072ed",
            "did:key:zQ3shtxV1FrJfhqE1dvxYRcCknWNjHc3c5X1y3ZSoPDi2aur2",
        ),
        (
            "6b0b91287ae3348f8c2f2552d766f30e3604867e34adc37ccbb74a8e6b893e02",
            "did:key:zQ3shZc2QzApp2oymGvQbzP8eKheVshBHbU4ZYjeXqwSKEn6N",
        ),
        (
            "c0a6a7c560d37d7ba81ecee9543721ff48fea3e0fb827d42c1868226540fac15",
            "did:key:zQ3shadCps5JLAHcZiuX5YUtWHHL8ysBJqFLWvjZDKAWUBGzy",
        ),
        (
            "175a232d440be1e0788f25488a73d9416c04b6f924bea6354bf05dd2f1a75133",
            "did:key:zQ3shptjE6JwdkeKN4fcpnYQY3m9Cet3NiHdAfpvSUZBFoKBj",
        ),
    ] {
        let sk = SigningKey::from_bytes(KeyCurve::K256, &hex::decode(priv_hex).unwrap()).unwrap();
        assert_eq!(sk.verifying_key().to_did_key(), expected_did_key);
        let sk_rt = SigningKey::from_multibase(&sk.to_multibase()).unwrap();
        assert_eq!(sk_rt.verifying_key(), sk.verifying_key());
    }

    // Official w3c_didkey_P256.json vector
    let p256_sk = SigningKey::from_bytes(
        KeyCurve::P256,
        &hex::decode("82ebbd63ebbd9ff60141a69bd4c9be282f2415e8eafa9d42c0ed396daccca979").unwrap(),
    )
    .unwrap();
    assert_eq!(
        p256_sk.verifying_key().to_did_key(),
        "did:key:zDnaeTiq1PdzvZXUaMdezchcMJQpBdH2VN4pgrrEhMCCbmwSb"
    );

    // Official legacy 65-byte uncompressed K-256 vector from specs/did/en.mdx
    let legacy_uncompressed = VerifyingKey::from_legacy_multibase(
        KeyCurve::K256,
        "zQYEBzXeuTM9UR3rfvNag6L3RNAs5pQZyYPsomTsgQhsxLdEgCrPTLgFna8yqCnxPpNT7DBk6Ym3dgPKNu86vt9GR",
    )
    .unwrap();
    let multikey_compressed =
        VerifyingKey::from_multikey("zQ3shXjHeiBuRCKmM36cuYnm7YEMzhGnCmCyW92sRJ9pribSF").unwrap();
    assert_eq!(legacy_uncompressed, multikey_compressed);

    // 100-iteration sign/verify low-S stress check on BOTH K256 and P256!
    for curve in [KeyCurve::K256, KeyCurve::P256] {
        let sk = SigningKey::generate(curve).unwrap();
        let vk = sk.verifying_key();
        for i in 0u32..100 {
            let payload = format!("atproto-low-s-check-{curve:?}-{i}");
            let sig = sk.sign(payload.as_bytes());
            assert!(
                vk.verify(payload.as_bytes(), &sig).is_ok(),
                "curve {curve:?} iteration {i} emitted non-low-S or unverifiable signature!"
            );
        }
    }
}

#[test]
fn k256_secp256k1_low_s_sign_verify_and_rejection() {
    let sk = SigningKey::generate(KeyCurve::K256).expect("k256 keygen");
    let vk = sk.verifying_key();
    assert!(vk.to_multikey().starts_with("zQ3sh"));
    let msg = b"atproto-k256-secp256k1-low-s-verification";
    let sig = sk.sign(msg);
    assert_eq!(sig.len(), 64);
    vk.verify(msg, &sig).expect("valid k256 low-S signature");

    let mut tampered = sig;
    tampered[0] ^= 0xFF;
    assert!(vk.verify(msg, &tampered).is_err(), "tampered k256 signature must fail");
    assert!(vk.verify(b"different-message", &sig).is_err());
}

#[test]
fn p256_secp256r1_low_s_sign_verify_and_rejection() {
    let sk = SigningKey::generate(KeyCurve::P256).expect("p256 keygen");
    let vk = sk.verifying_key();
    assert!(vk.to_multikey().starts_with("zDn"));
    let msg = b"atproto-p256-secp256r1-low-s-verification";
    let sig = sk.sign(msg);
    assert_eq!(sig.len(), 64);
    vk.verify(msg, &sig).expect("valid p256 low-S signature");

    let mut tampered = sig;
    tampered[63] ^= 0x01;
    assert!(vk.verify(msg, &tampered).is_err(), "tampered p256 signature must fail");
    assert!(vk.verify(b"different-message", &sig).is_err());
}
