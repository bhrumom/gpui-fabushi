//! Official `atproto-interop-tests` (`056e5741`), `indigo` (`c6fa5eee`), and `atproto` (`fe4a2fe4`)
//! conformance tests for MST, Sync 1.1 Inversion, Commit v3, CARv1, BlobRef & Signed Labels (`BSKY-F04`).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use atproto_core::cbor::{DrislValue, decode_atproto_base64, from_drisl_cbor, to_drisl_cbor};
use atproto_core::{
    AtprotoError, BlobOrLegacy, BlobRef, CarV1Reader, CarV1Writer, CidV1, CommitV3, Datetime, Did,
    DidDocument, EMPTY_MST_ROOT_CID_STR, KeyCurve, MstEntryData, MstNodeData, MstTree, SignedLabel,
    SigningKey, SyncCommitOp, Tid, UnsignedLabel, VerificationMethod, VerifyingKey,
    common_prefix_len, decode_uvarint, invert_ops_verify, is_valid_mst_key, mst_key_depth,
};
use serde_json::{Value as JsonValue, json};

const LEAF_VAL_STR: &str = "bafyreie5cvv4h45feadgeuwhbcutmh6t2ceseocckahdoe6uat64zmz454";

fn leaf_val() -> CidV1 {
    CidV1::from_str(LEAF_VAL_STR).unwrap()
}

#[test]
fn mst_key_heights_common_prefix_and_allowable_keys() {
    // ALL 9 official mst/key_heights.json vectors
    for (key, expected) in [
        ("", 0u32),
        ("asdf", 0),
        ("blue", 1),
        ("2653ae71", 0),
        ("88bfafc7", 2),
        ("2a92d355", 4),
        ("884976f5", 6),
        ("app.bsky.feed.post/454397e440ec", 4),
        ("app.bsky.feed.post/9adeb165882c", 8),
    ] {
        assert_eq!(mst_key_depth(key.as_bytes()), expected, "key '{key}'");
    }

    // Representative + complete sampling of mst/example_keys.txt (digit at index 1 == exact height)
    let example_keys = [
        "A0/374913", "A1/076595", "A2/827942", "A3/578971", "A4/055903", "A5/518415",
        "B0/601692", "B1/986427", "B2/827649", "B3/095483", "B4/774183", "B5/116729",
        "C0/451630", "C1/438573", "C2/014073", "C3/564755", "C4/134079", "C5/141153",
        "D0/952776", "D1/834852", "D2/269196", "D3/038750", "D4/052059", "D5/563177",
        "E0/670489", "E1/091396", "E2/819540", "E3/391311", "E4/820614", "E5/512478",
        "F0/697858", "F1/085263", "F2/483591", "F3/409933", "F4/789697", "F5/271416",
        "G0/765327", "G1/209912", "G2/611528", "G3/649394", "G4/585887", "G5/298495",
        "H0/131238", "H1/566929", "H2/618272", "H3/500151", "H4/841548", "H5/642354",
        "Z0/425878", "Z1/127557", "Z2/441927", "Z3/064474", "Z4/888344", "Z5/977983",
    ];
    for key in example_keys {
        let expected_h = u32::from(key.as_bytes()[1] - b'0');
        assert_eq!(mst_key_depth(key.as_bytes()), expected_h, "example key '{key}'");
    }

    // ALL 13 official mst/common_prefix.json vectors
    for (a, b, expected) in [
        ("", "", 0usize),
        ("abc", "abc", 3),
        ("", "abc", 0),
        ("abc", "", 0),
        ("ab", "abc", 2),
        ("abc", "ab", 2),
        ("abcde", "abc", 3),
        ("abc", "abcde", 3),
        ("abcde", "abc1", 3),
        ("abcde", "abb", 2),
        ("abcde", "qbb", 0),
        ("abc", "abc\0", 3),
        ("abc\0", "abc", 3),
    ] {
        assert_eq!(common_prefix_len(a.as_bytes(), b.as_bytes()), expected);
    }

    // ALL 30 official allowable/disallowed MST key vectors
    for valid in [
        "coll/3jui7kd54zh2y",
        "coll/self",
        "coll/example.com",
        "com.example/rkey",
        "coll/~1.2-3_",
        "coll/dHJ1ZQ",
        "coll/pre:fix",
        "coll/_",
    ] {
        assert!(is_valid_mst_key(valid), "expected valid MST key '{valid}'");
    }
    let overlong_key = format!("coll/{}", "a".repeat(1024));
    for invalid in [
        "",
        "asdf",
        "nested/collection/asdf",
        "coll/",
        "/rkey",
        "coll/jalapeñoA",
        "coll/coöperative",
        "coll/abc💩",
        "coll/key$",
        "coll/key%",
        "coll/key(",
        "coll/key)",
        "coll/key+",
        "coll/key=",
        "coll/@handle",
        "coll/any space",
        "coll/#extra",
        "coll/any+space",
        "coll/number[3]",
        "coll/dHJ1ZQ==",
        "coll/\"quote\"",
        overlong_key.as_str(),
    ] {
        assert!(!is_valid_mst_key(invalid), "expected invalid MST key '{invalid}'");
    }
}

#[test]
fn mst_known_deterministic_root_cids_and_order_independence() {
    let v = leaf_val();

    // 1. Empty tree
    let mut empty = MstTree::new();
    assert_eq!(empty.height(), 0);
    assert_eq!(empty.root_cid().unwrap().to_string(), EMPTY_MST_ROOT_CID_STR);

    // 2. Trivial (1 key, layer 0)
    let mut t = MstTree::new();
    t.put(b"com.example.record/3jqfcqzm3fo2j", v).unwrap();
    assert_eq!(t.height(), 0);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreibj4lsc3aqnrvphp5xmrnfoorvru4wynt6lwidqbm2623a6tatzdu"
    );

    // 3. Single layer-2 entry
    let mut t = MstTree::new();
    t.put(b"com.example.record/3jqfcqzm3fx2j", v).unwrap();
    assert_eq!(t.height(), 2);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreih7wfei65pxzhauoibu3ls7jgmkju4bspy4t2ha2qdjnzqvoy33ai"
    );
    // Deleting the sole height-2 key resets root height back to 0!
    assert_eq!(t.delete(b"com.example.record/3jqfcqzm3fx2j").unwrap(), Some(v));
    assert_eq!(t.height(), 0);
    assert_eq!(t.root_cid().unwrap().to_string(), EMPTY_MST_ROOT_CID_STR);

    // 4. Simple 5-key tree
    let mut t = MstTree::from_map([
        ("com.example.record/3jqfcqzm3fp2j", v),
        ("com.example.record/3jqfcqzm3fr2j", v),
        ("com.example.record/3jqfcqzm3fs2j", v),
        ("com.example.record/3jqfcqzm3ft2j", v),
        ("com.example.record/3jqfcqzm4fc2j", v),
    ])
    .unwrap();
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreicmahysq4n6wfuxo522m6dpiy7z7qzym3dzs756t5n7nfdgccwq7m"
    );

    // 5. Trim top on delete
    let mut t = MstTree::from_map([
        ("com.example.record/3jqfcqzm3fn2j", v),
        ("com.example.record/3jqfcqzm3fo2j", v),
        ("com.example.record/3jqfcqzm3fp2j", v),
        ("com.example.record/3jqfcqzm3fs2j", v),
        ("com.example.record/3jqfcqzm3ft2j", v),
        ("com.example.record/3jqfcqzm3fu2j", v),
    ])
    .unwrap();
    assert_eq!(t.height(), 1);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreifnqrwbk6ffmyaz5qtujqrzf5qmxf7cbxvgzktl4e3gabuxbtatv4"
    );
    t.delete(b"com.example.record/3jqfcqzm3fs2j").unwrap();
    assert_eq!(t.height(), 0);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreie4kjuxbwkhzg2i5dljaswcroeih4dgiqq6pazcmunwt2byd725vi"
    );

    // 6. Insertion splitting two layers down & re-merge on delete
    let start_keys = [
        "com.example.record/3jqfcqzm3fo2j",
        "com.example.record/3jqfcqzm3fp2j",
        "com.example.record/3jqfcqzm3fr2j",
        "com.example.record/3jqfcqzm3fs2j",
        "com.example.record/3jqfcqzm3ft2j",
        "com.example.record/3jqfcqzm3fz2j",
        "com.example.record/3jqfcqzm4fc2j",
        "com.example.record/3jqfcqzm4fd2j",
        "com.example.record/3jqfcqzm4ff2j",
        "com.example.record/3jqfcqzm4fg2j",
        "com.example.record/3jqfcqzm4fh2j",
    ];
    let mut t = MstTree::from_map(start_keys.iter().map(|k| (*k, v))).unwrap();
    assert_eq!(t.height(), 1);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreiettyludka6fpgp33stwxfuwhkzlur6chs4d2v4nkmq2j3ogpdjem"
    );
    t.put(b"com.example.record/3jqfcqzm3fx2j", v).unwrap();
    assert_eq!(t.height(), 2);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreid2x5eqs4w4qxvc5jiwda4cien3gw2q6cshofxwnvv7iucrmfohpm"
    );
    t.delete(b"com.example.record/3jqfcqzm3fx2j").unwrap();
    assert_eq!(t.height(), 1);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreiettyludka6fpgp33stwxfuwhkzlur6chs4d2v4nkmq2j3ogpdjem"
    );

    // 7. New layer two higher than existing (empty intermediate nodes)
    let mut t = MstTree::from_map([
        ("com.example.record/3jqfcqzm3ft2j", v),
        ("com.example.record/3jqfcqzm3fz2j", v),
    ])
    .unwrap();
    assert_eq!(t.height(), 0);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreidfcktqnfmykz2ps3dbul35pepleq7kvv526g47xahuz3rqtptmky"
    );
    t.put(b"com.example.record/3jqfcqzm3fx2j", v).unwrap();
    assert_eq!(t.height(), 2);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreiavxaxdz7o7rbvr3zg2liox2yww46t7g6hkehx4i4h3lwudly7dhy"
    );
    t.delete(b"com.example.record/3jqfcqzm3fx2j").unwrap();
    assert_eq!(t.height(), 0);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreidfcktqnfmykz2ps3dbul35pepleq7kvv526g47xahuz3rqtptmky"
    );
    t.put(b"com.example.record/3jqfcqzm3fx2j", v).unwrap();
    t.put(b"com.example.record/3jqfcqzm4fd2j", v).unwrap();
    assert_eq!(t.height(), 2);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreig4jv3vuajbsybhyvb7gggvpwh2zszwfyttjrj6qwvcsp24h6popu"
    );
    t.delete(b"com.example.record/3jqfcqzm4fd2j").unwrap();
    assert_eq!(t.height(), 2);
    assert_eq!(
        t.root_cid().unwrap().to_string(),
        "bafyreiavxaxdz7o7rbvr3zg2liox2yww46t7g6hkehx4i4h3lwudly7dhy"
    );

    // 200-key deterministic order-independence + full blockstore reload + full deletion
    let keys: Vec<String> = (0..200)
        .map(|i| format!("app.bsky.feed.post/rec-{i:04}"))
        .collect();
    let mut fwd = MstTree::new();
    let mut rev = MstTree::new();
    for k in &keys {
        fwd.put(k.as_bytes(), v).unwrap();
    }
    for k in keys.iter().rev() {
        rev.put(k.as_bytes(), v).unwrap();
    }
    let (fwd_cid, blocks) = fwd.export_blocks().unwrap();
    assert_eq!(fwd_cid, rev.root_cid().unwrap());
    let reloaded = MstTree::from_blocks(fwd_cid, &blocks).unwrap();
    assert_eq!(reloaded.list().unwrap().len(), 200);
    for k in &keys {
        assert_eq!(fwd.delete(k.as_bytes()).unwrap(), Some(v));
    }
    assert_eq!(fwd.root_cid().unwrap().to_string(), EMPTY_MST_ROOT_CID_STR);
    assert_eq!(fwd.height(), 0);
}

#[test]
fn mst_dag_and_cycle_dos_rejection() {
    let v = leaf_val();
    // Build a legitimate height-0 leaf block and reference it TWICE from a height-1 root (diamond DAG!).
    let shared_child = MstNodeData {
        l: None,
        e: vec![MstEntryData {
            p: 0,
            k: b"A0/374913".to_vec(),
            v,
            t: None,
        }],
    };
    let child_bytes = shared_child.to_cbor().unwrap();
    let child_cid = CidV1::cid_for_dag_cbor(&child_bytes);

    let root_data = MstNodeData {
        l: Some(child_cid),
        e: vec![MstEntryData {
            p: 0,
            k: b"B1/986427".to_vec(),
            v,
            t: Some(child_cid), // duplicate pointer to same child CID!
        }],
    };
    let root_bytes = root_data.to_cbor().unwrap();
    let root_cid = CidV1::cid_for_dag_cbor(&root_bytes);

    // Loaded diamond DAG MUST be rejected with DuplicateMstNodeCid.
    let mut blocks = BTreeMap::new();
    blocks.insert(child_cid, child_bytes);
    blocks.insert(root_cid, root_bytes.clone());
    assert_eq!(
        MstTree::from_blocks(root_cid, &blocks).unwrap_err(),
        AtprotoError::DuplicateMstNodeCid
    );

    // Unloaded shared-stub diamond DAG MUST ALSO be rejected with DuplicateMstNodeCid.
    let mut stub_only_blocks = BTreeMap::new();
    stub_only_blocks.insert(root_cid, root_bytes);
    assert_eq!(
        MstTree::from_blocks(root_cid, &stub_only_blocks).unwrap_err(),
        AtprotoError::DuplicateMstNodeCid
    );
}

#[test]
fn sync_1_1_all_six_commit_proof_inversion_fixtures() {
    let v = leaf_val();
    struct ProofCase {
        name: &'static str,
        keys: &'static [&'static str],
        adds: &'static [&'static str],
        dels: &'static [&'static str],
        root_before: &'static str,
        root_after: &'static str,
        blocks_in_proof: &'static [&'static str],
    }

    let cases = [
        ProofCase {
            name: "two deep split",
            keys: &["A0/374913", "B1/986427", "C0/451630", "E0/670489", "F1/085263", "G0/765327"],
            adds: &["D2/269196"],
            dels: &[],
            root_before: "bafyreicraprx2xwnico4tuqir3ozsxpz46qkcpox3obf5bagicqwurghpy",
            root_after: "bafyreihvay6pazw3dfa47u5d2tn3rd6pa57sr37bo5bqyvjuqc73ib65my",
            blocks_in_proof: &[
                "bafyreieazvzmba35p4phksumwfoklwe5o4ncmo7otud74idcyv4orrbzxi",
                "bafyreie4227qpa4vbtbpnsvuhp322b776vjuhxsidi5hxp2gawumr4m3de",
                "bafyreid44jgimksqqdratyste2moqu6zo4h6co2pknjppfoiplsqxtuxae",
                "bafyreiaerlvitye7fjjwodkshtbqqdsmfsdjtnlz4vs6y4trnddshsmd5a",
                "bafyreihvay6pazw3dfa47u5d2tn3rd6pa57sr37bo5bqyvjuqc73ib65my",
            ],
        },
        ProofCase {
            name: "two deep leafless split",
            keys: &["A0/374913", "B0/601692", "D0/952776", "E0/670489"],
            adds: &["C2/014073"],
            dels: &[],
            root_before: "bafyreialm5sgf7pijawbschsjpdevid5rss5ip3d4n4w6cc4mhu53sfl4i",
            root_after: "bafyreibxh4iztp5l2yshz3ectg2qjpeyprpw2gogao3pvceowpq3k3thya",
            blocks_in_proof: &[
                "bafyreih7dxytqtcjv3cfia3fi3wxofeip62teqkpynnkxisxqwfchfb4bu",
                "bafyreiaqbymlnvpklmogx75gozjl3y73gva43jbgwcrqu2pp5g5ejou5vm",
                "bafyreicfh3st5ghtnoqyyvznjv4lhfnvl7qsndempx35i4tcmoxakqbgrm",
                "bafyreieyjrrai6igjceyxzkajrxgxz37da2eufb33anvesb4ev6yzztauu",
                "bafyreibxh4iztp5l2yshz3ectg2qjpeyprpw2gogao3pvceowpq3k3thya",
            ],
        },
        ProofCase {
            name: "add on edge with neighbor two layers down",
            keys: &["A0/374913", "B2/827649", "C0/451630"],
            adds: &["D2/269196"],
            dels: &[],
            root_before: "bafyreigc6ay2qwfk7kuevvrczummpd64nknfo4yxpaooknfymzyb7u3ntq",
            root_after: "bafyreign6kxoll35r5f2ske6hjx7vg56aw3jn6r5hcopgrepzafpvohr2a",
            blocks_in_proof: &[
                "bafyreieazvzmba35p4phksumwfoklwe5o4ncmo7otud74idcyv4orrbzxi",
                "bafyreidicvcjgrpm5bmhm3ndh2ysqfhgzk4chwn3m4kuvwkenfusspb4uy",
                "bafyreign6kxoll35r5f2ske6hjx7vg56aw3jn6r5hcopgrepzafpvohr2a",
            ],
        },
        ProofCase {
            name: "merge and split in multi-op commit",
            keys: &["A0/374913", "B2/827649", "D2/269196", "E0/670489"],
            adds: &["C2/014073"],
            dels: &["B2/827649", "D2/269196"],
            root_before: "bafyreiceld4icym4qjmdcn3dfgtxt7t66hdgyhvigessgmkvb56dx6amgi",
            root_after: "bafyreigkalika3taqauapfha556lo36zzcjoiifny5xeru6yis3nxw5ruq",
            blocks_in_proof: &[
                "bafyreid44jgimksqqdratyste2moqu6zo4h6co2pknjppfoiplsqxtuxae",
                "bafyreihytu6onh476trave25zuo63ziebkeong2755sc5nmf55uzdawgt4",
                "bafyreigkalika3taqauapfha556lo36zzcjoiifny5xeru6yis3nxw5ruq",
                "bafyreidnnkrdkcaswbflgtdsxm7nzs7p5f2rdous6wrlupzstuwqu5pfgm",
                "bafyreia2kq243hqq3volwlzkbzzphoeqauk54sc5h7vgogq4ei5fjizxvy",
            ],
        },
        ProofCase {
            name: "complex multi-op commit",
            keys: &[
                "B0/601692",
                "C2/014073",
                "D0/952776",
                "E2/819540",
                "F0/697858",
                "H0/131238",
            ],
            adds: &["A2/827942", "G2/611528"],
            dels: &["C2/014073"],
            root_before: "bafyreigr3plnts7dax6yokvinbhcqpyicdfgg6npvvyx6okc5jo55slfqi",
            root_after: "bafyreiftrcrbhrwmi37u4egedlg56gk3jeh3tvmqvwgowoifuklfysyx54",
            blocks_in_proof: &[
                "bafyreih62n3gjbzzvlicuggpfydyzrp3ssyx7hdgtltd3sct3ribm3u73e",
                "bafyreihrjhuoynjvgteuefin5vwnqmupyfzvmytdobpstqt3mbawgw5qhm",
                "bafyreibevzst4gzkxo263syohlmq3lpxdvpjhlpyqx2ay3moh43lifydca",
                "bafyreifsdd7dv2neal7zjhyrsvndkaocelqlpgfxwo4utoq2g77klih37e",
                "bafyreid2wwyroodj2lxx2obikac74q77lsn6vqkoetlqqwwnr3criwlcvy",
                "bafyreie55b224oljhykpsxdjq4ajn2ysksud7qm347s6kn2ei6a775faum",
                "bafyreiftrcrbhrwmi37u4egedlg56gk3jeh3tvmqvwgowoifuklfysyx54",
            ],
        },
        ProofCase {
            name: "split with earlier leaves on same layer",
            keys: &[
                "app.bsky.feed.post/3lo3kqqljmfe2",
                "app.bsky.feed.post/3log4547dm6h2",
                "app.bsky.feed.post/3log45inogon2",
                "app.bsky.feed.post/3logaodrh74d2",
                "app.bsky.feed.post/3logteazog2n2",
                "app.bsky.feed.post/3lon5cqsbwrj2",
                "app.bsky.feed.repost/3l6sjhvqonco2",
            ],
            adds: &["app.bsky.feed.post/3lon5dzeaihj2"],
            dels: &[],
            root_before: "bafyreigfcsro2up7qi7l3rxdpg7n6gjtteotkmgrrqztl5oy2tf4ncl4ji",
            root_after: "bafyreig33hsjiplaixvmccy65n7rn3in5nsbtcittzx6k3w5wjfhk2sg3a",
            blocks_in_proof: &[
                "bafyreig33hsjiplaixvmccy65n7rn3in5nsbtcittzx6k3w5wjfhk2sg3a",
                "bafyreih2rhjm3apcghihwfojv2em7noqkgt5qyjcnxux7do674m464oc3m",
                "bafyreiajhswkduap4zvqvfhth3skdgckmk2eb5gow7vv3gvj45f4fqwmxm",
            ],
        },
    ];

    for case in &cases {
        let mut before = MstTree::from_map(case.keys.iter().map(|k| (*k, v))).unwrap();
        let before_cid = before.root_cid().unwrap();
        assert_eq!(
            before_cid.to_string(),
            case.root_before,
            "case '{}' rootBeforeCommit mismatch",
            case.name
        );

        let mut after = before.clone();
        let mut ops = Vec::new();
        for add in case.adds {
            after.put(add.as_bytes(), v).unwrap();
            ops.push(SyncCommitOp::Create {
                path: (*add).to_owned(),
                cid: v,
            });
        }
        for del in case.dels {
            after.delete(del.as_bytes()).unwrap();
            ops.push(SyncCommitOp::Delete {
                path: (*del).to_owned(),
                prev: v,
            });
        }

        let (after_cid, all_after_blocks) = after.export_blocks().unwrap();
        assert_eq!(
            after_cid.to_string(),
            case.root_after,
            "case '{}' rootAfterCommit mismatch",
            case.name
        );

        // Verify our covering_proof + diff_against covers EVERY official block in `blocksInProof`.
        let mut generated_proof = after.diff_against(&mut before).unwrap();
        for op in &ops {
            let cov = after.covering_proof(op.path().as_bytes()).unwrap();
            generated_proof.extend(cov);
        }
        let expected_proof_cids: BTreeSet<CidV1> = case
            .blocks_in_proof
            .iter()
            .map(|s| CidV1::from_str(s).unwrap())
            .collect();
        for expected_cid in &expected_proof_cids {
            assert!(
                generated_proof.contains_key(expected_cid),
                "case '{}': generated proof missing expected block {expected_cid}",
                case.name
            );
        }

        // Extract ONLY the official minimal `blocksInProof` slice and run Sync 1.1 inversion!
        let minimal_proof_blocks: BTreeMap<CidV1, Vec<u8>> = expected_proof_cids
            .iter()
            .map(|c| (*c, all_after_blocks.get(c).unwrap().clone()))
            .collect();

        // Succeeds in forward op order AND reversed op order!
        invert_ops_verify(after_cid, before_cid, &minimal_proof_blocks, &ops)
            .unwrap_or_else(|e| panic!("case '{}' inversion failed: {e}", case.name));
        let mut reversed_ops = ops.clone();
        reversed_ops.reverse();
        invert_ops_verify(after_cid, before_cid, &minimal_proof_blocks, &reversed_ops)
            .unwrap_or_else(|e| panic!("case '{}' reversed inversion failed: {e}", case.name));

        // Negative test: wrong prevData MUST fail
        let fake_prev = CidV1::cid_for_dag_cbor(b"wrong-prev-data");
        assert!(invert_ops_verify(after_cid, fake_prev, &minimal_proof_blocks, &ops).is_err());

        // Negative test: removing the root block MUST fail
        let mut incomplete = minimal_proof_blocks.clone();
        incomplete.remove(&after_cid);
        assert!(invert_ops_verify(after_cid, before_cid, &incomplete, &ops).is_err());
    }

    // Negative Sync 1.1 guards: duplicate op path & >200 ops
    let dup_ops = vec![
        SyncCommitOp::Create {
            path: "app.bsky.feed.post/a".to_owned(),
            cid: v,
        },
        SyncCommitOp::Create {
            path: "app.bsky.feed.post/a".to_owned(),
            cid: v,
        },
    ];
    let empty_cid = CidV1::from_str(EMPTY_MST_ROOT_CID_STR).unwrap();
    assert!(invert_ops_verify(empty_cid, empty_cid, &BTreeMap::new(), &dup_ops).is_err());

    let too_many_ops: Vec<SyncCommitOp> = (0..201)
        .map(|i| SyncCommitOp::Create {
            path: format!("app.bsky.feed.post/k{i}"),
            cid: v,
        })
        .collect();
    assert!(invert_ops_verify(empty_cid, empty_cid, &BTreeMap::new(), &too_many_ops).is_err());
}

#[test]
fn commit_v3_prev_null_and_signature_verification() {
    let did = Did::parse("did:plc:7iza6de2dwap2sbkpav7c6c6").unwrap();
    let data_cid = CidV1::from_str(EMPTY_MST_ROOT_CID_STR).unwrap();
    let rev = Tid::parse("3jzfcijpj2z2a").unwrap();

    for curve in [KeyCurve::K256, KeyCurve::P256] {
        let sk = SigningKey::generate(curve).unwrap();
        let vk = sk.verifying_key();

        let mut commit = CommitV3::new_unsigned(did.clone(), data_cid, rev.clone(), None);
        commit.sign(&sk).unwrap();
        commit.verify(&vk).unwrap();

        let cbor = commit.to_cbor().unwrap();
        // Verify "prev": null is EXPLICITLY serialized in DRISL-CBOR!
        let DrislValue::Map(ref raw_map) = from_drisl_cbor(&cbor).unwrap() else {
            panic!("expected CBOR map");
        };
        assert_eq!(raw_map.get("prev"), Some(&DrislValue::Null));
        assert_eq!(raw_map.len(), 6);

        let decoded = CommitV3::from_cbor(&cbor).unwrap();
        assert_eq!(decoded, commit);
        assert_eq!(decoded.cid().unwrap(), CidV1::cid_for_dag_cbor(&cbor));

        // Commit missing "prev" key MUST fail deserialization!
        let mut missing_prev = raw_map.clone();
        missing_prev.remove("prev");
        let bad_cbor = to_drisl_cbor(&DrislValue::Map(missing_prev)).unwrap();
        assert!(CommitV3::from_cbor(&bad_cbor).is_err());
    }
}

#[test]
fn car_v1_byte_exact_fixture_and_security_rejections() {
    // Official 5-block byte-exact fixture from bluesky-social/atproto packages/car/tests/car-file-fixtures.json
    let fixture_root = "bafyreiapldaco7m23c7qzc4w42r7kxmcswm64nkindtuh4vwztrpoe7m5m";
    let fixture_blocks: [(&str, &str); 5] = [
        (
            "bafyreiapldaco7m23c7qzc4w42r7kxmcswm64nkindtuh4vwztrpoe7m5m",
            "oWR0ZXN0ZHJvb3Q",
        ),
        (
            "bafyreieteuyxvbvjbvuhsuo54qx6r3tnjxtp3ub6kb66rdjml3murxjcsy",
            "oWR0ZXN0WQEAM32TVA//xgHS9Gtukp0vw6whQ+TnlwF9czt5A7Dxz/URSbryc9Pdw7HESX+jC2oPI/6rwKbhSml2kxJo4MaUeIg/HWI9ixxALw5gIF/I0JC3ejXVAu1Pw6bI9RWa5TgIvAnSow0pJ6jbaaWHlxCpqqHCNHUYbIC14D9k+RK3yS0h2g+O+gRUETQt8t4jOKxEhD037cYEuJCD+fWzFoLkEkrPdUWeqlFQxGt6bflCYjZFgiZKFUo72afR3XM16+jOlhOl+EtuqFcijYJ6MIB53qI8P8HMC2RVH0Mv8UYWLcWatl+CNLykEjesnMar5CvZT8j4w5EyEiS09iD4r6bljg",
        ),
        (
            "bafyreiahvdwcywzm35id7hajal5l73p4bnoyaowgckeatd6sbxsacoo5jq",
            "oWR0ZXN0WID81CSnkdKi0OBexCStL5gex6Fkehtg7R9Jaww7LFuJC/6Or9Cdb58I+6T9Kjqhf1bf5t5WLbTGt8HOlf1Ysl3wqfdxdxnRZYjyng8YjEmH2Twkc//moluskzywxfOwhRXsXI7SYt36OUkS8AKDzmhTijOG2XWSa2QvU3iSSjP8zw",
        ),
        (
            "bafyreictawwxwjuto6csptbtktbbgwkrryqoakgyb3qovakgiqjzmvzi6a",
            "oWR0ZXN0RBnEJSE",
        ),
        (
            "bafyreierfkr6cwv2ux5hk6hp5qh5fhgzyr4yicad5m3pyu3ndaatyqucxu",
            "oWR0ZXN0WQH09xLXHen1UTIPEap18egWK6OiRVQ4oLBqjfBVQGdiSsmsIn8uXDM6wp63kCrYWLvXoI0dREVW6+RUjoQIbmDhiKbEUTuLbcFiJnwD5gSlkXdUEwO4UeLfvcAsDJXel5lLaOlOeRTfA3Wf+rEEpr/ccCuwOATBPZBjPrneFVQu8UdsvTu5W144tGxp/ptBsMBqM3yLYkYYHNRrjcAI7iFiszsfKzo28GyM199Jko11mcVhNQ8KHZS72jbsWW/HyfJsL1M/dn6sDCfIaro66mTLRddSQaheQL4NBW5FEgLUBO2VDuBT9fVIl2IwQcijZAOakjLkS1sY2SyUmdsicqGRalnOrVlC5iWQcwHDXLzm9GWz/vfuoF+jzWsdpo6cjT5MIN8uXpzoZRSjH1+UXFxCzFhXkDwL/xJUq8u/0OFGp0mzDc7RLO3gC7X/ENaVPtz/wQaZ3q00EeHvDuiaxHdKIesf/+IkbqS1XjKtaHemB511MFiVf7l2OcqsUU12A5VMreqWPwbAHLgFRDPWiLS0D7yEF3KJX1IupxBmidQMT+SlmCp7FZMdJeHJ3pzpbQv+EoKSXja7it2D2uYsMcTn2DGhlVYsCcQd8PVNKZmPXuC7D82N4sh8p2XVW4LbsDfNTOrgHLX7zRX31VNa47w5Uc03Wuk",
        ),
    ];
    let fixture_car_b64 = "OqJlcm9vdHOB2CpYJQABcRIgD1jAJ32a2L8Mi5bmo/VdgpWZ7jVIaOdD8rbM4vcT7OtndmVyc2lvbgEvAXESIA9YwCd9mti/DIuW5qP1XYKVme41SGjnQ/K2zOL3E+zroWR0ZXN0ZHJvb3StAgFxEiCTJTF6hqkNaHlR3eQv6O5tTeb90D5QfeiNLF7ZSN0ilqFkdGVzdFkBADN9k1QP/8YB0vRrbpKdL8OsIUPk55cBfXM7eQOw8c/1EUm68nPT3cOxxEl/owtqDyP+q8Cm4UppdpMSaODGlHiIPx1iPYscQC8OYCBfyNCQt3o11QLtT8OmyPUVmuU4CLwJ0qMNKSeo22mlh5cQqaqhwjR1GGyAteA/ZPkSt8ktIdoPjvoEVBE0LfLeIzisRIQ9N+3GBLiQg/n1sxaC5BJKz3VFnqpRUMRrem35QmI2RYImShVKO9mn0d1zNevozpYTpfhLbqhXIo2CejCAed6iPD/BzAtkVR9DL/FGFi3FmrZfgjS8pBI3rJzGq+Qr2U/I+MORMhIktPYg+K+m5Y6sAQFxEiAHqOwsWyzfUD+cCQL6v+38C12AOsYSiAmP0g3kATndTKFkdGVzdFiA/NQkp5HSotDgXsQkrS+YHsehZHobYO0fSWsMOyxbiQv+jq/QnW+fCPuk/So6oX9W3+beVi20xrfBzpX9WLJd8Kn3cXcZ0WWI8p4PGIxJh9k8JHP/5qJbrJM8sMXzsIUV7FyO0mLd+jlJEvACg85oU4ozhtl1kmtkL1N4kkoz/M8vAXESIFMFrXsmk3eFJ8wzVMITWVGOIOAo2A7g6oFGRBOWVyjwoWR0ZXN0RBnEJSGhBAFxEiCRKqPhWrql+nV47+wP0pzZxHmECAPrNvxTbRgBPEKCvaFkdGVzdFkB9PcS1x3p9VEyDxGqdfHoFiujokVUOKCwao3wVUBnYkrJrCJ/LlwzOsKet5Aq2Fi716CNHURFVuvkVI6ECG5g4YimxFE7i23BYiZ8A+YEpZF3VBMDuFHi373ALAyV3peZS2jpTnkU3wN1n/qxBKa/3HArsDgEwT2QYz653hVULvFHbL07uVteOLRsaf6bQbDAajN8i2JGGBzUa43ACO4hYrM7Hys6NvBsjNffSZKNdZnFYTUPCh2Uu9o27Flvx8nybC9TP3Z+rAwnyGq6Oupky0XXUkGoXkC+DQVuRRIC1ATtlQ7gU/X1SJdiMEHIo2QDmpIy5EtbGNkslJnbInKhkWpZzq1ZQuYlkHMBw1y85vRls/737qBfo81rHaaOnI0+TCDfLl6c6GUUox9flFxcQsxYV5A8C/8SVKvLv9DhRqdJsw3O0Szt4Au1/xDWlT7c/8EGmd6tNBHh7w7omsR3SiHrH//iJG6ktV4yrWh3pgeddTBYlX+5djnKrFFNdgOVTK3qlj8GwBy4BUQz1oi0tA+8hBdyiV9SLqcQZonUDE/kpZgqexWTHSXhyd6c6W0L/hKCkl42u4rdg9rmLDHE59gxoZVWLAnEHfD1TSmZj17guw/NjeLIfKdl1VuC27A3zUzq4By1+80V99VTWuO8OVHNN1rp";

    let expected_car_bytes = decode_atproto_base64(fixture_car_b64).unwrap();
    let parsed = CarV1Reader::read(&expected_car_bytes).unwrap();
    assert_eq!(parsed.header().version, 1);
    assert_eq!(parsed.header().roots.len(), 1);
    assert_eq!(parsed.header().roots[0].to_string(), fixture_root);
    assert_eq!(parsed.blocks().len(), 5);

    let mut writer = CarV1Writer::new(vec![CidV1::from_str(fixture_root).unwrap()]);
    for (idx, (cid_str, b64)) in fixture_blocks.iter().enumerate() {
        let cid = CidV1::from_str(cid_str).unwrap();
        let data = decode_atproto_base64(b64).unwrap();
        assert_eq!(parsed.blocks()[idx], (cid, data.clone()));
        writer.add_block(cid, data);
    }
    let reencoded = writer.finish().unwrap();
    assert_eq!(reencoded, expected_car_bytes, "CARv1 round-trip must be byte-exact");

    // Tampering with block bytes MUST fail verified read with CarHashMismatch!
    let mut tampered = expected_car_bytes.clone();
    let last_idx = tampered.len() - 1;
    tampered[last_idx] ^= 0x01;
    assert!(matches!(
        CarV1Reader::read(&tampered),
        Err(AtprotoError::CarHashMismatch { .. })
    ));
    // Unchecked read succeeds forensically on tampered block bytes.
    assert!(CarV1Reader::read_unchecked(&tampered).is_ok());

    // Overlong varint, truncated varint, and multi-root single-root rejection
    assert!(decode_uvarint(&[0x80, 0x00]).is_err());
    assert!(decode_uvarint(&[0x81]).is_err());
    let multi_root_car = CarV1Writer::new(vec![
        CidV1::from_str(fixture_root).unwrap(),
        CidV1::from_str(LEAF_VAL_STR).unwrap(),
    ])
    .finish()
    .unwrap();
    assert!(CarV1Reader::read(&multi_root_car).is_ok());
    assert!(CarV1Reader::read_with_single_root(&multi_root_car).is_err());
}

#[test]
fn blob_ref_legacy_blob_and_live_indigo_signed_label() {
    // 1. BlobRef modern & zero-size & read-only LegacyBlobRef
    let empty_blob = BlobRef::from_bytes(b"", "application/octet-stream").unwrap();
    assert_eq!(empty_blob.size, 0);
    let blob_json = serde_json::to_value(&empty_blob).unwrap();
    let rt_blob: BlobRef = serde_json::from_value(blob_json).unwrap();
    assert_eq!(rt_blob, empty_blob);

    let legacy_json = json!({
        "cid": "bafkreiccldh766hwcnuxnf2wh6jgzepf2nlu2lvcllt63eww5p6chi4ity",
        "mimeType": "image/jpeg"
    });
    let parsed_legacy: BlobOrLegacy = serde_json::from_value(legacy_json).unwrap();
    assert!(parsed_legacy.is_legacy());
    assert_eq!(parsed_legacy.size(), None);
    assert_eq!(parsed_legacy.mime_type(), "image/jpeg");

    // Invalid BlobRef (string size, missing ref, extra key) rejected
    assert!(serde_json::from_value::<BlobRef>(json!({
        "$type": "blob",
        "ref": {"$link": "bafkreiccldh766hwcnuxnf2wh6jgzepf2nlu2lvcllt63eww5p6chi4ity"},
        "mimeType": "image/jpeg",
        "size": "10000"
    })).is_err());
    assert!(serde_json::from_value::<BlobRef>(json!({
        "$type": "blob",
        "ref": {"$link": "bafkreiccldh766hwcnuxnf2wh6jgzepf2nlu2lvcllt63eww5p6chi4ity"},
        "mimeType": "image/jpeg",
        "size": 10000,
        "extra": true
    })).is_err());

    // 2. Real live `indigo` signed label interop fixture (`bladerunner`)
    let label_multikey = "zQ3shcnfWLQN1bY4d2patsEAYFzy4xp1zdckEvHsV7S4ocTnC";
    let label_vk = VerifyingKey::from_multikey(label_multikey).unwrap();
    let raw_label_json: JsonValue = serde_json::from_str(
        r#"{"ver":1,"src":"did:plc:n3timvoib5nau7gvwd6cshap","uri":"did:plc:44ybard66vv44zksje25o7dz","val":"bladerunner","cts":"2024-10-23T17:51:19.128Z","sig":{"$bytes":"uCRNA5mTzh078T5xZtkvLEt/O+z0gsKM3aqRI/lVAB8ZtbMnznwS/JwHopZE40JhNNDj80z8gsDLAp/hWqG5Pg"}}"#,
    )
    .unwrap();
    let mut signed_label = SignedLabel::from_json(&raw_label_json).unwrap();
    signed_label.verify(&label_vk).unwrap();

    // Verify canonicalization strips `$type` and `neg: false` on incoming JSON!
    let mut noisy_json = raw_label_json.clone();
    noisy_json
        .as_object_mut()
        .unwrap()
        .insert("$type".to_owned(), json!("com.atproto.label.defs#label"));
    noisy_json
        .as_object_mut()
        .unwrap()
        .insert("neg".to_owned(), json!(false));
    let canonicalized = SignedLabel::from_json(&noisy_json).unwrap();
    canonicalized.verify(&label_vk).unwrap();
    let reencoded_json = canonicalized.to_json().unwrap();
    assert!(reencoded_json.get("$type").is_none());
    assert!(reencoded_json.get("neg").is_none());

    // DID Document verification: MUST succeed with `#atproto_label` and MUST NEVER fall back to `#atproto`!
    let labeler_did = Did::parse("did:plc:n3timvoib5nau7gvwd6cshap").unwrap();
    let doc_only_atproto = DidDocument {
        context: vec![],
        id: labeler_did.clone(),
        also_known_as: vec![],
        verification_method: vec![VerificationMethod {
            id: "#atproto".to_owned(),
            key_type: "Multikey".to_owned(),
            controller: labeler_did.as_str().to_owned(),
            public_key_multibase: Some(label_multikey.to_owned()),
        }],
        service: vec![],
    };
    assert_eq!(
        signed_label.verify_with_did_doc(&doc_only_atproto),
        Err(AtprotoError::MissingLabelSigningKey),
        "label verification MUST NEVER fall back to #atproto"
    );

    let doc_with_label_key = DidDocument {
        context: vec![],
        id: labeler_did.clone(),
        also_known_as: vec![],
        verification_method: vec![VerificationMethod {
            id: format!("{labeler_did}#atproto_label"),
            key_type: "Multikey".to_owned(),
            controller: labeler_did.as_str().to_owned(),
            public_key_multibase: Some(label_multikey.to_owned()),
        }],
        service: vec![],
    };
    signed_label.verify_with_did_doc(&doc_with_label_key).unwrap();

    // Mutating val or setting ver == 0 MUST fail!
    signed_label.label.val = "wrong".to_owned();
    assert!(signed_label.verify(&label_vk).is_err());
    signed_label.label.val = "bladerunner".to_owned();
    signed_label.label.ver = 0;
    assert!(signed_label.verify(&label_vk).is_err());

    // Fresh sign/verify with neg: true and exp
    let sk = SigningKey::generate(KeyCurve::P256).unwrap();
    let mut fresh = UnsignedLabel::new(
        labeler_did,
        "at://did:plc:44ybard66vv44zksje25o7dz/app.bsky.feed.post/3jzfcijpj2z2a",
        "bot",
        Datetime::parse("2025-01-01T00:00:00.000Z").unwrap(),
    );
    fresh.neg = true;
    fresh.exp = Some(Datetime::parse("2026-01-01T00:00:00.000Z").unwrap());
    let signed_fresh = fresh.sign(&sk).unwrap();
    signed_fresh.verify(&sk.verifying_key()).unwrap();
    let cbor_rt = SignedLabel::from_cbor(&signed_fresh.to_cbor().unwrap()).unwrap();
    assert_eq!(cbor_rt, signed_fresh);
    assert_eq!(cbor_rt.to_json().unwrap().get("neg"), Some(&json!(true)));
}

#[test]
fn sync_1_1_stub_root_collapse_and_e2e_car_commit_inversion_and_high_s_rejection() {
    let v = leaf_val();
    // 1. Stub-root collapse: tree has A0(h=0), commit creates B1(h=1) on the right edge.
    // Proof contains ONLY the new height-1 root block (NOT the A0 child block!).
    let mut before = MstTree::from_map([("A0/374913", v)]).unwrap();
    let prev_data_cid = before.root_cid().unwrap();

    let mut after = before.clone();
    after.put(b"B1/986427", v).unwrap();
    let (new_data_cid, after_blocks) = after.export_blocks().unwrap();

    // Provide ONLY the new root block so the left child (A0) is an unloaded stub!
    let mut root_only = BTreeMap::new();
    root_only.insert(new_data_cid, after_blocks.get(&new_data_cid).unwrap().clone());

    let ops = vec![SyncCommitOp::Create {
        path: "B1/986427".to_owned(),
        cid: v,
    }];
    invert_ops_verify(new_data_cid, prev_data_cid, &root_only, &ops)
        .expect("deleting edge root key must collapse onto unloaded stub CID == prevData");

    // 2. End-to-end CommitV3 + CARv1 + verify_commit_ops_inversion
    let did = Did::parse("did:plc:7iza6de2dwap2sbkpav7c6c6").unwrap();
    let sk = SigningKey::generate(KeyCurve::K256).unwrap();
    let mut commit = CommitV3::new_unsigned(
        did.clone(),
        new_data_cid,
        Tid::parse("3jzfcijpj2z2a").unwrap(),
        None,
    );
    commit.sign(&sk).unwrap();
    let commit_bytes = commit.to_cbor().unwrap();
    let commit_cid = CidV1::cid_for_dag_cbor(&commit_bytes);

    let mut writer = CarV1Writer::new(vec![commit_cid]);
    writer.add_block(commit_cid, commit_bytes);
    for (cid, data) in &root_only {
        writer.add_block(*cid, data.clone());
    }
    let car_bytes = writer.finish().unwrap();
    let (car_root, car_blocks) = CarV1Reader::read_with_single_root(&car_bytes).unwrap();
    assert_eq!(car_root, commit_cid);

    let decoded_commit = CommitV3::from_cbor(car_blocks.get(&car_root).unwrap()).unwrap();
    decoded_commit.verify(&sk.verifying_key()).unwrap();
    atproto_core::verify_commit_ops_inversion(&decoded_commit, prev_data_cid, &car_blocks, &ops)
        .unwrap();

    // 3. High-S malleable signature MUST be rejected on BOTH CommitV3::verify and SignedLabel::verify!
    // Flip s -> n - s on a K-256 commit signature and label signature by mutating via secp256k1 order.
    let k256_n: [u8; 32] = [
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFE, 0xBA, 0xAE, 0xDC, 0xE6, 0xAF, 0x48, 0xA0, 0x3B, 0xBF, 0xD2, 0x5E, 0x8C, 0xD0, 0x36,
        0x41, 0x41,
    ];
    fn negate_s_mod_n(sig: &[u8], n: &[u8; 32]) -> Vec<u8> {
        let mut out = sig.to_vec();
        let mut borrow = 0u16;
        for i in (0..32).rev() {
            let ni = u16::from(n[i]);
            let si = u16::from(sig[32 + i]) + borrow;
            if ni >= si {
                out[32 + i] = (ni - si) as u8;
                borrow = 0;
            } else {
                out[32 + i] = (ni + 256 - si) as u8;
                borrow = 1;
            }
        }
        out
    }

    let mut high_s_commit = decoded_commit.clone();
    high_s_commit.sig = Some(negate_s_mod_n(decoded_commit.sig.as_deref().unwrap(), &k256_n));
    assert_eq!(
        high_s_commit.verify(&sk.verifying_key()),
        Err(AtprotoError::NonLowSSignature)
    );

    let unsigned_lbl = UnsignedLabel::new(
        did,
        "at://did:plc:7iza6de2dwap2sbkpav7c6c6/app.bsky.feed.post/3jzfcijpj2z2a",
        "bot",
        Datetime::parse("2025-02-01T12:00:00.000Z").unwrap(),
    );
    let mut signed_lbl = unsigned_lbl.sign(&sk).unwrap();
    signed_lbl.verify(&sk.verifying_key()).unwrap();
    signed_lbl.sig = negate_s_mod_n(&signed_lbl.sig, &k256_n);
    assert_eq!(
        signed_lbl.verify(&sk.verifying_key()),
        Err(AtprotoError::NonLowSSignature)
    );
}
