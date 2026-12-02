//! Comprehensive BSKY-F05 Interop & Validation Tests:
//! - UAX #29 RichText grapheme counting, byte/grapheme limits, and UTF-8 byte-offset facets
//! - 2-item DRISL-CBOR `subscribeRepos` & `subscribeLabels` wire framing + Jetstream JSON
//! - Serde roundtrips & validation across `com.atproto.*`, `app.bsky.*`, `tools.ozone.*`, `app.fabushi.*`

use atproto_core::cbor::{AtBytes, decode_drisl_all, to_drisl_cbor_serde};
use atproto_core::cid::CidV1;
use atproto_core::crypto::{KeyCurve, SigningKey};
use atproto_core::label::{SignedLabel, UnsignedLabel};
use atproto_core::lexicon::app_bsky::actor::*;
use atproto_core::lexicon::app_bsky::bookmark::*;
use atproto_core::lexicon::app_bsky::draft::*;
use atproto_core::lexicon::app_bsky::embed::*;
use atproto_core::lexicon::app_bsky::feed::*;
use atproto_core::lexicon::app_bsky::graph::*;
use atproto_core::lexicon::app_bsky::labeler::*;
use atproto_core::lexicon::app_bsky::notification::*;
use atproto_core::lexicon::app_bsky::richtext::{ByteSlice, Facet, FacetFeature};
use atproto_core::lexicon::app_bsky::unspecced::*;
use atproto_core::lexicon::app_bsky::video::*;
use atproto_core::lexicon::com_atproto::admin::*;
use atproto_core::lexicon::com_atproto::identity::*;
use atproto_core::lexicon::com_atproto::label::*;
use atproto_core::lexicon::com_atproto::moderation::*;
use atproto_core::lexicon::com_atproto::repo::*;
use atproto_core::lexicon::com_atproto::server::*;
use atproto_core::lexicon::com_atproto::sync::*;
use atproto_core::lexicon::fabushi_bot::*;
use atproto_core::lexicon::tools_ozone::moderation::*;
use atproto_core::lexicon::tools_ozone::server::*;
use atproto_core::lexicon::tools_ozone::team::*;
use atproto_core::lexicon::{StrongRef, Validate, XrpcErrorBody};
use atproto_core::repo::BlobRef;
use atproto_core::richtext::*;
use atproto_core::syntax::{
    AtIdentifier, AtUri, Datetime, Did, Handle, Language, Nsid, NsidPattern, RecordKey, Tid,
};

fn sample_did(suffix: &str) -> Did {
    Did::parse(&format!("did:plc:{suffix}")).expect("valid did")
}

fn sample_handle(h: &str) -> Handle {
    Handle::parse(h).expect("valid handle")
}

fn sample_uri(s: &str) -> AtUri {
    AtUri::parse(s).expect("valid at-uri")
}

fn sample_dt() -> Datetime {
    Datetime::parse("2026-12-01T11:30:00.000Z").expect("valid datetime")
}

fn assert_validates<T: Validate>(value: &T) {
    value.validate().expect("expected Validate::validate to pass");
}

fn sample_cid(tag: &[u8]) -> CidV1 {
    CidV1::cid_for_dag_cbor(tag)
}

fn sample_blob(mime: &str, size: u64) -> BlobRef {
    BlobRef::new(CidV1::cid_for_raw(mime.as_bytes()), mime, size).expect("valid blob")
}

fn sample_strong_ref() -> StrongRef {
    StrongRef {
        uri: sample_uri("at://did:plc:alice123456789012345678/app.bsky.feed.post/3k2yihcrp6f2c"),
        cid: sample_cid(b"post-record"),
    }
}

fn sample_profile_basic() -> ProfileViewBasic {
    ProfileViewBasic {
        did: sample_did("alice123456789012345678"),
        handle: sample_handle("alice.bsky.social"),
        display_name: Some("Alice 蓝天".to_owned()),
        pronouns: Some("she/her".to_owned()),
        avatar: Some("https://cdn.example.com/avatar.jpg".to_owned()),
        associated: Some(ProfileAssociated {
            lists: Some(1),
            feedgens: Some(2),
            starter_packs: Some(1),
            labeler: Some(false),
            chat: Some(ProfileAssociatedChat {
                allow_incoming: "following".to_owned(),
            }),
            activity_subscription: Some(ProfileAssociatedActivitySubscription {
                allow_subscriptions: "followers".to_owned(),
            }),
        }),
        viewer: Some(ActorViewerState::default()),
        labels: Some(vec![]),
        created_at: Some(sample_dt()),
        verification: Some(VerificationState {
            verifications: vec![VerificationView {
                issuer: sample_did("verifier123456789012345"),
                uri: sample_uri(
                    "at://did:plc:verifier123456789012345/app.bsky.graph.verification/3k2yihcrp6f2c",
                ),
                is_valid: true,
                created_at: sample_dt(),
            }],
            verified_status: "valid".to_owned(),
            trusted_verifier_status: "none".to_owned(),
        }),
        status: None,
    }
}

fn sample_profile_view() -> ProfileView {
    ProfileView {
        did: sample_did("alice123456789012345678"),
        handle: sample_handle("alice.bsky.social"),
        display_name: Some("Alice".to_owned()),
        pronouns: None,
        description: Some("Building ATProto in Rust".to_owned()),
        avatar: None,
        associated: None,
        indexed_at: Some(sample_dt()),
        created_at: Some(sample_dt()),
        viewer: None,
        labels: None,
        verification: None,
        status: None,
    }
}

fn sample_post_view() -> PostView {
    PostView {
        uri: sample_uri("at://did:plc:alice123456789012345678/app.bsky.feed.post/3k2yihcrp6f2c"),
        cid: sample_cid(b"post-view"),
        author: sample_profile_basic(),
        record: serde_json::json!({
            "$type": "app.bsky.feed.post",
            "text": "Hello ATProto!",
            "createdAt": "2026-12-01T11:30:00.000Z"
        }),
        embed: None,
        bookmark_count: Some(2),
        reply_count: Some(3),
        repost_count: Some(4),
        like_count: Some(5),
        quote_count: Some(1),
        indexed_at: sample_dt(),
        viewer: Some(PostViewerState {
            bookmarked: Some(true),
            reply_disabled: Some(false),
            embedding_disabled: Some(false),
            ..Default::default()
        }),
        labels: Some(vec![]),
        threadgate: None,
    }
}

#[test]
fn richtext_uax29_graphemes_vs_utf8_bytes() {
    // ZWJ family emoji = 25 UTF-8 bytes, 1 extended grapheme cluster
    let family = "👨‍👩‍👧‍👦";
    assert_eq!(family.len(), 25);
    assert_eq!(grapheme_len(family), 1);

    // Skin-tone modifier = 8 UTF-8 bytes, 1 extended grapheme cluster
    let thumbs = "👍🏽";
    assert_eq!(thumbs.len(), 8);
    assert_eq!(grapheme_len(thumbs), 1);

    // Regional indicator flag = 8 UTF-8 bytes, 1 extended grapheme cluster
    let flag = "🇯🇵";
    assert_eq!(flag.len(), 8);
    assert_eq!(grapheme_len(flag), 1);

    // Combining acute accent = 3 UTF-8 bytes, 1 extended grapheme cluster
    let combining = "e\u{0301}";
    assert_eq!(combining.len(), 3);
    assert_eq!(grapheme_len(combining), 1);

    // 300 CJK chars = 900 bytes, 300 graphemes -> PASS; 301 -> FAIL
    let cjk_300 = "蓝".repeat(300);
    assert_eq!(cjk_300.len(), 900);
    assert_eq!(grapheme_len(&cjk_300), 300);
    validate_post_text(&cjk_300).expect("300 CJK graphemes must pass");

    let cjk_301 = "蓝".repeat(301);
    assert!(validate_post_text(&cjk_301).is_err());

    // 120 ZWJ family emojis = 3000 bytes, 120 graphemes -> PASS; 121 (3025 bytes) -> FAIL
    let zwj_120 = family.repeat(120);
    assert_eq!(zwj_120.len(), 3000);
    assert_eq!(grapheme_len(&zwj_120), 120);
    validate_post_text(&zwj_120).expect("exact 3000 bytes / 120 graphemes must pass");

    let zwj_121 = family.repeat(121);
    assert_eq!(zwj_121.len(), 3025);
    assert_eq!(grapheme_len(&zwj_121), 121);
    assert!(validate_post_text(&zwj_121).is_err());
}

#[test]
fn richtext_utf8_byte_offsets_extraction_and_validation() {
    let text = "你好👨‍👩‍👧‍👦🚀 @alice.bsky.social #蓝天 https://bsky.app/profile/a";
    let alice_did = sample_did("alice123456789012345678");

    // Without resolver: extracts link & hashtag, captures mention draft
    let detailed_unres = extract_facets_detailed(text, |_| None);
    assert_eq!(detailed_unres.facets.len(), 2);
    assert_eq!(detailed_unres.unresolved_mentions.len(), 1);
    assert_eq!(
        detailed_unres.unresolved_mentions[0].handle.as_str(),
        "alice.bsky.social"
    );
    assert_eq!(
        slice_facet_text(text, &detailed_unres.unresolved_mentions[0].index).unwrap(),
        "@alice.bsky.social"
    );
    assert_eq!(extract_mention_drafts(text).len(), 1);
    assert_eq!(extract_facets(text).len(), 2);

    // With resolver: extracts all 3 facets with exact UTF-8 byte offsets
    let facets = extract_facets_with_resolver(text, |h| {
        (h.as_str() == "alice.bsky.social").then(|| alice_did.clone())
    });
    assert_eq!(facets.len(), 3);
    validate_facets(text, &facets).expect("extracted facets must validate");

    // Exact UTF-8 offsets: "你好"(6) + "👨‍👩‍👧‍👦"(25) + "🚀"(4) + " "(1) = 36
    assert_eq!(facets[0].index, ByteSlice::new(36, 54));
    assert_eq!(slice_facet_text(text, &facets[0].index).unwrap(), "@alice.bsky.social");
    assert_eq!(
        facets[0].features[0],
        FacetFeature::Mention {
            did: alice_did.clone()
        }
    );

    assert_eq!(facets[1].index, ByteSlice::new(55, 62));
    assert_eq!(slice_facet_text(text, &facets[1].index).unwrap(), "#蓝天");
    assert_eq!(
        facets[1].features[0],
        FacetFeature::Tag {
            tag: "蓝天".to_owned()
        }
    );

    assert_eq!(facets[2].index, ByteSlice::new(63, 89));
    assert_eq!(
        slice_facet_text(text, &facets[2].index).unwrap(),
        "https://bsky.app/profile/a"
    );
    assert_eq!(
        facets[2].features[0],
        FacetFeature::Link {
            uri: "https://bsky.app/profile/a".to_owned()
        }
    );

    // Edge cases: trailing punctuation, balanced parens, pure-numeric tags rejected, email ignored
    let tricky = "Email foo@bar.com, ping @bob.bsky.social., ignore #123 #2026, keep #rust_2026! and (https://en.wikipedia.org/wiki/Rust_(lang)).";
    let bob_did = sample_did("bob12345678901234567890");
    let tricky_facets = extract_facets_with_resolver(tricky, |h| {
        (h.as_str() == "bob.bsky.social").then(|| bob_did.clone())
    });
    assert_eq!(tricky_facets.len(), 3);
    assert_eq!(slice_facet_text(tricky, &tricky_facets[0].index).unwrap(), "@bob.bsky.social");
    assert_eq!(slice_facet_text(tricky, &tricky_facets[1].index).unwrap(), "#rust_2026");
    assert_eq!(
        slice_facet_text(tricky, &tricky_facets[2].index).unwrap(),
        "https://en.wikipedia.org/wiki/Rust_(lang)"
    );

    // Validation rejects mid-UTF-8-char-boundary, inverted range, out-of-bounds, empty features, >64g tag
    let mid_utf8 = Facet {
        index: ByteSlice::new(1, 3), // byte 1 is inside '你' (bytes 0..3)
        features: vec![FacetFeature::Tag { tag: "ok".to_owned() }],
    };
    assert!(validate_facets(text, &[mid_utf8]).is_err());

    let inverted = Facet {
        index: ByteSlice::new(10, 10),
        features: vec![FacetFeature::Tag { tag: "ok".to_owned() }],
    };
    assert!(validate_facets(text, &[inverted]).is_err());

    let oob = Facet {
        index: ByteSlice::new(0, text.len() + 1),
        features: vec![FacetFeature::Tag { tag: "ok".to_owned() }],
    };
    assert!(validate_facets(text, &[oob]).is_err());

    let empty_features = Facet {
        index: ByteSlice::new(0, 6),
        features: vec![],
    };
    assert!(validate_facets(text, &[empty_features]).is_err());

    let huge_tag = Facet {
        index: ByteSlice::new(0, 6),
        features: vec![FacetFeature::Tag {
            tag: "a".repeat(65),
        }],
    };
    assert!(validate_facets(text, &[huge_tag]).is_err());
}

#[test]
fn com_atproto_firehose_2item_drisl_cbor_and_jetstream() {
    let did = sample_did("alice123456789012345678");
    let commit_cid = sample_cid(b"commit-v3");
    let prev_data_cid = sample_cid(b"prev-mst-root");
    let rec_cid = sample_cid(b"post-rec");
    let rev = Tid::parse("3k2yihcrp6f2c").unwrap();
    let prev_rev = Tid::parse("3k2yihcrp6f2b").unwrap();

    // 1. Test ALL 5 subscribeRepos message variants + error frame
    let messages = vec![
        SubscribeReposMessage::Commit(CommitEvent {
            seq: 42,
            rebase: false,
            too_big: false,
            repo: did.clone(),
            commit: commit_cid,
            rev: rev.clone(),
            since: Some(prev_rev.clone()),
            blocks: AtBytes(vec![0x01, 0x02, 0x03, 0x04]),
            ops: vec![
                RepoOp {
                    action: "create".to_owned(),
                    path: "app.bsky.feed.post/3k2yihcrp6f2c".to_owned(),
                    cid: Some(rec_cid),
                    prev: None,
                },
                RepoOp {
                    action: "delete".to_owned(),
                    path: "app.bsky.feed.like/3k2yihcrp6f2a".to_owned(),
                    cid: None,
                    prev: Some(sample_cid(b"old-like")),
                },
            ],
            blobs: vec![],
            prev_data: Some(prev_data_cid),
            time: sample_dt(),
        }),
        SubscribeReposMessage::Sync(SyncEvent {
            seq: 43,
            did: did.clone(),
            blocks: AtBytes(vec![0xAA, 0xBB]),
            rev: rev.clone(),
            time: sample_dt(),
        }),
        SubscribeReposMessage::Identity(IdentityEvent {
            seq: 44,
            did: did.clone(),
            time: sample_dt(),
            handle: Some(sample_handle("alice.bsky.social")),
        }),
        SubscribeReposMessage::Account(AccountEvent {
            seq: 45,
            did: did.clone(),
            time: sample_dt(),
            active: false,
            status: Some(AccountStatus::Suspended),
        }),
        SubscribeReposMessage::Info(InfoEvent {
            name: "OutdatedCursor".to_owned(),
            message: Some("Requested cursor too old".to_owned()),
        }),
    ];

    for msg in &messages {
        let frame_bytes = encode_firehose_frame(msg).expect("encode firehose frame");
        let raw_items = decode_drisl_all(&frame_bytes).expect("valid 2-item DRISL stream");
        assert_eq!(raw_items.len(), 2, "must encode as EXACTLY 2 DRISL-CBOR items");
        let decoded = decode_firehose_frame(&frame_bytes).expect("decode firehose frame");
        assert_eq!(decoded, FirehoseFrame::Message(msg.clone()));
    }

    // Error frame (op = -1)
    let err_frame = SubscribeReposErrorFrame {
        error: "FutureCursor".to_owned(),
        message: Some("cursor ahead of head".to_owned()),
    };
    let err_bytes = encode_firehose_error(&err_frame).expect("encode error frame");
    assert_eq!(decode_drisl_all(&err_bytes).unwrap().len(), 2);
    assert_eq!(
        decode_firehose_frame(&err_bytes).unwrap(),
        FirehoseFrame::Error(err_frame)
    );

    // Strict rejection of 0-item, 1-item, and 3-item frames
    assert!(decode_firehose_frame(&[]).is_err());
    let one_item = to_drisl_cbor_serde(&SubscribeReposFrameHeader {
        op: 1,
        t: Some("#info".to_owned()),
    })
    .unwrap();
    assert!(decode_firehose_frame(&one_item).is_err());

    let mut three_items = encode_firehose_frame(&messages[4]).unwrap();
    three_items.extend_from_slice(&to_drisl_cbor_serde(&123i64).unwrap());
    assert!(decode_firehose_frame(&three_items).is_err());

    // 2. subscribeLabels 2-item DRISL-CBOR with real ECDSA-signed Label + "bot" global label
    assert!(KNOWN_GLOBAL_LABELS.contains(&"bot"));
    assert_eq!(serde_json::to_string(&LabelValue::Bot).unwrap(), "\"bot\"");
    assert_eq!(
        serde_json::from_str::<LabelValue>("\"bot\"").unwrap(),
        LabelValue::Bot
    );

    let label_key = SigningKey::generate(KeyCurve::K256).unwrap();
    let unsigned = UnsignedLabel::new(
        sample_did("labeler1234567890123456"),
        did.as_str(),
        "bot",
        sample_dt(),
    );
    let signed = unsigned.sign(&label_key).unwrap();
    let wire_label: Label = signed.clone().into();
    let labels_msg = SubscribeLabelsMessage::Labels(LabelsEvent {
        seq: 7,
        labels: vec![wire_label],
    });
    let lbl_bytes = encode_labels_frame(&labels_msg).unwrap();
    assert_eq!(decode_drisl_all(&lbl_bytes).unwrap().len(), 2);
    let decoded_lbl_frame = decode_labels_frame(&lbl_bytes).unwrap();
    let SubscribeLabelsFrame::Message(SubscribeLabelsMessage::Labels(decoded_evt)) =
        decoded_lbl_frame
    else {
        panic!("expected #labels message");
    };
    let roundtripped_signed: SignedLabel = decoded_evt.labels[0].clone().try_into().unwrap();
    roundtripped_signed
        .verify(&label_key.verifying_key())
        .expect("signed label surviving 2-item DRISL-CBOR frame must verify");

    // Reject 1-item and 3-item subscribeLabels frames
    assert!(decode_labels_frame(&one_item).is_err());
    let mut lbl_three = lbl_bytes.clone();
    lbl_three.extend_from_slice(&to_drisl_cbor_serde(&true).unwrap());
    assert!(decode_labels_frame(&lbl_three).is_err());

    // 3. Jetstream JSON envelope & options_update
    let jet = JetstreamEvent {
        did: did.clone(),
        time_us: 1_725_911_162_329_308,
        kind: JetstreamEventKind::Commit,
        commit: Some(JetstreamCommit {
            rev: rev.clone(),
            operation: "create".to_owned(),
            collection: Nsid::parse("app.bsky.feed.post").unwrap(),
            rkey: RecordKey::parse("3k2yihcrp6f2c").unwrap(),
            record: Some(serde_json::json!({"text": "hello jetstream"})),
            cid: Some(rec_cid),
        }),
        identity: None,
        account: None,
    };
    let jet_json = serde_json::to_string(&jet).unwrap();
    assert!(jet_json.contains("\"time_us\":1725911162329308"));
    assert_eq!(serde_json::from_str::<JetstreamEvent>(&jet_json).unwrap(), jet);

    let opts = JetstreamOptionsUpdate {
        message_type: "options_update".to_owned(),
        payload: JetstreamOptionsUpdatePayload {
            wanted_collections: vec![NsidPattern::parse("app.bsky.feed.*").unwrap()],
            wanted_dids: vec![did.clone()],
            max_message_size_bytes: Some(1_000_000),
        },
    };
    assert_validates(&opts);
    let opts_json = serde_json::to_string(&opts).unwrap();
    assert_eq!(
        serde_json::from_str::<JetstreamOptionsUpdate>(&opts_json).unwrap(),
        opts
    );

    // 4. Moderation reasonMisleadingBot + Server/Repo/Identity/Admin roundtrips
    let report = CreateReportInput {
        reason_type: ModerationReasonType::ReasonMisleadingBot,
        reason: Some("Undisclosed automation".to_owned()),
        subject: ReportSubject::RepoRef { did: did.clone() },
        mod_tool: None,
    };
    report.validate().unwrap();
    let report_json = serde_json::to_string(&report).unwrap();
    assert!(report_json.contains("tools.ozone.report.defs#reasonMisleadingBot"));
    assert_eq!(
        serde_json::from_str::<CreateReportInput>(&report_json).unwrap(),
        report
    );

    let apply = ApplyWritesInput {
        repo: AtIdentifier::Did(did.clone()),
        validate: Some(true),
        writes: vec![
            ApplyWriteOp::Create {
                collection: Nsid::parse("app.bsky.feed.post").unwrap(),
                rkey: None,
                value: serde_json::json!({"text": "hi"}),
            },
            ApplyWriteOp::Delete {
                collection: Nsid::parse("app.bsky.feed.like").unwrap(),
                rkey: RecordKey::parse("3k2yihcrp6f2c").unwrap(),
            },
        ],
        swap_commit: Some(commit_cid),
    };
    apply.validate().unwrap();
    assert_eq!(
        serde_json::from_value::<ApplyWritesInput>(serde_json::to_value(&apply).unwrap()).unwrap(),
        apply
    );

    let xrpc_err = XrpcErrorBody::new("InvalidSwap", Some("commit mismatch".to_owned()));
    assert_eq!(
        serde_json::from_value::<XrpcErrorBody>(serde_json::to_value(&xrpc_err).unwrap()).unwrap(),
        xrpc_err
    );
    let resolve_out = ResolveHandleOutput { did: did.clone() };
    assert_eq!(
        serde_json::from_value::<ResolveHandleOutput>(serde_json::to_value(&resolve_out).unwrap())
            .unwrap(),
        resolve_out
    );
    let admin_status = UpdateSubjectStatusInput {
        subject: AdminSubject::RepoRef { did },
        takedown: Some(StatusAttr {
            applied: true,
            reference: Some("case-1".to_owned()),
        }),
        deactivated: None,
    };
    assert_eq!(
        serde_json::from_value::<UpdateSubjectStatusInput>(
            serde_json::to_value(&admin_status).unwrap()
        )
        .unwrap(),
        admin_status
    );
    let app_pass = CreateAppPasswordInput {
        name: "bot-runner".to_owned(),
        privileged: Some(true),
    };
    app_pass.validate().unwrap();
}

#[test]
fn app_bsky_records_embeds_views_and_all_16_preferences() {
    let did = sample_did("alice123456789012345678");
    let strong = sample_strong_ref();

    // 1. ALL 6 Embed Record types + validation
    let img_embed = EmbedImages {
        images: vec![EmbedImage {
            image: sample_blob("image/jpeg", 500_000),
            alt: "Sunset".to_owned(),
            aspect_ratio: Some(AspectRatio {
                width: 16,
                height: 9,
            }),
        }],
    };
    let ext_embed = EmbedExternal {
        external: ExternalObject {
            uri: "https://bsky.app".to_owned(),
            title: "Bluesky".to_owned(),
            description: "ATProto social".to_owned(),
            thumb: Some(sample_blob("image/png", 200_000)),
        },
    };
    let rec_embed = EmbedRecord {
        record: strong.clone(),
    };
    let rwm_embed = EmbedRecordWithMedia {
        record: rec_embed.clone(),
        media: EmbedMedia::Images(img_embed.clone()),
    };
    let vid_embed = EmbedVideo {
        video: sample_blob("video/mp4", 10_000_000),
        captions: Some(vec![VideoCaption {
            lang: Language::parse("en").unwrap(),
            file: sample_blob("text/vtt", 1_024),
        }]),
        alt: Some("Demo clip".to_owned()),
        aspect_ratio: Some(AspectRatio {
            width: 1920,
            height: 1080,
        }),
        presentation: Some("default".to_owned()),
    };
    let gallery_embed = EmbedGallery {
        images: (0..6)
            .map(|i| EmbedImage {
                image: sample_blob("image/webp", 100_000),
                alt: format!("Slide {i}"),
                aspect_ratio: None,
            })
            .collect(),
    };

    for embed in [
        RecordEmbed::Images(img_embed.clone()),
        RecordEmbed::External(ext_embed),
        RecordEmbed::Record(rec_embed),
        RecordEmbed::RecordWithMedia(rwm_embed),
        RecordEmbed::Video(vid_embed),
        RecordEmbed::Gallery(gallery_embed),
    ] {
        embed.validate().expect("valid embed");
        let json = serde_json::to_string(&embed).unwrap();
        assert_eq!(serde_json::from_str::<RecordEmbed>(&json).unwrap(), embed);
    }

    // Negative embed validation checks
    let too_many_imgs = EmbedImages {
        images: (0..5)
            .map(|_| EmbedImage {
                image: sample_blob("image/png", 100),
                alt: String::new(),
                aspect_ratio: None,
            })
            .collect(),
    };
    assert!(too_many_imgs.validate().is_err());

    let oversized_img = EmbedImage {
        image: sample_blob("image/png", 2_000_001),
        alt: String::new(),
        aspect_ratio: None,
    };
    assert!(oversized_img.validate().is_err());

    let bad_aspect = AspectRatio {
        width: 0,
        height: 100,
    };
    assert!(bad_aspect.validate().is_err());

    let bad_video_mime = EmbedVideo {
        video: sample_blob("video/webm", 1000),
        captions: None,
        alt: None,
        aspect_ratio: None,
        presentation: None,
    };
    assert!(bad_video_mime.validate().is_err());

    // 2. ALL Embed Views including viewNotFound / viewBlocked / viewDetached
    let embed_views = vec![
        EmbedView::Record(EmbedRecordView {
            record: EmbedRecordViewUnion::ViewNotFound(ViewNotFound {
                uri: strong.uri.clone(),
                not_found: true,
            }),
        }),
        EmbedView::Record(EmbedRecordView {
            record: EmbedRecordViewUnion::ViewBlocked(ViewBlocked {
                uri: strong.uri.clone(),
                blocked: true,
                author: BlockedAuthor {
                    did: did.clone(),
                    viewer: None,
                },
            }),
        }),
        EmbedView::Record(EmbedRecordView {
            record: EmbedRecordViewUnion::ViewDetached(ViewDetached {
                uri: strong.uri.clone(),
                detached: true,
            }),
        }),
        EmbedView::Video(EmbedVideoView {
            cid: sample_cid(b"vid"),
            playlist: "https://video.example.com/playlist.m3u8".to_owned(),
            thumbnail: None,
            alt: Some("Clip".to_owned()),
            aspect_ratio: Some(AspectRatio {
                width: 16,
                height: 9,
            }),
            presentation: Some("gif".to_owned()),
        }),
        EmbedView::Gallery(EmbedGalleryView {
            images: vec![EmbedImageView {
                thumb: "https://cdn.example.com/t.jpg".to_owned(),
                fullsize: "https://cdn.example.com/f.jpg".to_owned(),
                alt: "Alt".to_owned(),
                aspect_ratio: None,
            }],
        }),
    ];
    for view in &embed_views {
        let json = serde_json::to_string(view).unwrap();
        assert_eq!(serde_json::from_str::<EmbedView>(&json).unwrap(), *view);
    }

    // 3. Post, Threadgate, Postgate, ThreadViewNode
    let post = PostRecord {
        text: "Hello #rust".to_owned(),
        facets: Some(extract_facets("Hello #rust")),
        reply: Some(ReplyRef {
            root: strong.clone(),
            parent: strong.clone(),
        }),
        embed: Some(RecordEmbed::Images(img_embed)),
        langs: Some(vec![Language::parse("en").unwrap()]),
        labels: Some(RecordLabels::SelfLabels(SelfLabels {
            values: vec![SelfLabel {
                val: "bot".to_owned(),
            }],
        })),
        tags: Some(vec!["rust".to_owned()]),
        created_at: sample_dt(),
    };
    post.validate().expect("valid post");
    let post_json = post.to_record_json().unwrap();
    assert_eq!(post_json["$type"], "app.bsky.feed.post");
    assert_eq!(serde_json::from_value::<PostRecord>(post_json).unwrap(), post);

    let mut bad_post_langs = post.clone();
    bad_post_langs.langs = Some(vec![
        Language::parse("en").unwrap(),
        Language::parse("zh").unwrap(),
        Language::parse("ja").unwrap(),
        Language::parse("fr").unwrap(),
    ]);
    assert!(bad_post_langs.validate().is_err());

    let tg = ThreadgateRecord {
        post: strong.uri.clone(),
        allow: Some(vec![
            ThreadgateAllowRule::MentionRule {},
            ThreadgateAllowRule::FollowerRule {},
            ThreadgateAllowRule::FollowingRule {},
            ThreadgateAllowRule::ListRule {
                list: sample_uri("at://did:plc:alice123456789012345678/app.bsky.graph.list/3k2yihcrp6f2c"),
            },
        ]),
        created_at: sample_dt(),
        hidden_replies: Some(vec![]),
    };
    tg.validate().unwrap();
    assert_eq!(
        serde_json::from_value::<ThreadgateRecord>(serde_json::to_value(&tg).unwrap()).unwrap(),
        tg
    );

    let pg = PostgateRecord {
        created_at: sample_dt(),
        post: strong.uri.clone(),
        detached_embedding_uris: Some(vec![strong.uri.clone()]),
        embedding_rules: Some(vec![PostgateEmbeddingRule::DisableRule {}]),
    };
    pg.validate().unwrap();
    assert_eq!(
        serde_json::from_value::<PostgateRecord>(serde_json::to_value(&pg).unwrap()).unwrap(),
        pg
    );

    let thread = ThreadViewNode::ThreadViewPost(Box::new(ThreadViewPost {
        post: sample_post_view(),
        parent: Some(Box::new(ThreadViewNode::NotFoundPost(NotFoundPost {
            uri: strong.uri.clone(),
            not_found: true,
        }))),
        replies: Some(vec![ThreadViewNode::BlockedPost(BlockedPost {
            uri: strong.uri.clone(),
            blocked: true,
            author: BlockedAuthor {
                did: did.clone(),
                viewer: None,
            },
        })]),
        thread_context: Some(ThreadContext::default()),
    }));
    assert_eq!(
        serde_json::from_value::<ThreadViewNode>(serde_json::to_value(&thread).unwrap()).unwrap(),
        thread
    );

    // 4. ProfileRecord + ALL 16 Preferences variants
    let profile = ProfileRecord {
        display_name: Some("Alice Bot".to_owned()),
        description: Some("First-class ATProto AI citizen".to_owned()),
        pronouns: Some("it/its".to_owned()),
        website: Some("https://example.com".to_owned()),
        avatar: Some(sample_blob("image/png", 500_000)),
        banner: Some(sample_blob("image/jpeg", 900_000)),
        labels: Some(RecordLabels::SelfLabels(SelfLabels {
            values: vec![SelfLabel {
                val: "bot".to_owned(),
            }],
        })),
        joined_via_starter_pack: None,
        pinned_post: Some(strong.clone()),
        links: Some(vec![strong.clone()]),
        created_at: Some(sample_dt()),
    };
    profile.validate().unwrap();

    let all_16_prefs = vec![
        Preferences::AdultContentPref(AdultContentPref { enabled: true }),
        Preferences::ContentLabelPref(ContentLabelPref {
            labeler_did: Some(did.clone()),
            label: "bot".to_owned(),
            visibility: "show".to_owned(),
        }),
        Preferences::SavedFeedsPref(SavedFeedsPref {
            pinned: vec![strong.uri.clone()],
            saved: vec![strong.uri.clone()],
            timeline_index: Some(0),
        }),
        Preferences::SavedFeedsPrefV2(SavedFeedsPrefV2 {
            items: vec![SavedFeed {
                id: "1".to_owned(),
                feed_type: "timeline".to_owned(),
                value: "following".to_owned(),
                pinned: true,
            }],
        }),
        Preferences::PersonalDetailsPref(PersonalDetailsPref {
            birth_date: Some(sample_dt()),
        }),
        Preferences::FeedViewPref(FeedViewPref {
            feed: "home".to_owned(),
            hide_replies: Some(false),
            hide_replies_by_unfollowed: Some(false),
            hide_replies_by_like_count: Some(2),
            hide_reposts: Some(false),
            hide_quote_posts: Some(false),
        }),
        Preferences::ThreadViewPref(ThreadViewPref {
            sort: Some("hotness".to_owned()),
            prioritize_followed_users: Some(true),
        }),
        Preferences::InterestsPref(InterestsPref {
            tags: vec!["rust".to_owned(), "ai".to_owned()],
        }),
        Preferences::MutedWordsPref(MutedWordsPref {
            items: vec![MutedWord {
                id: Some("mw1".to_owned()),
                value: "spoilers".to_owned(),
                targets: vec!["content".to_owned(), "tag".to_owned()],
                actor_target: Some("all".to_owned()),
                expires_at: None,
            }],
        }),
        Preferences::HiddenPostsPref(HiddenPostsPref {
            items: vec![strong.uri.clone()],
        }),
        Preferences::BskyAppStatePref(BskyAppStatePref {
            active_progress_guide: Some(BskyAppProgressGuide {
                guide: "follow-10".to_owned(),
            }),
            queued_nudges: Some(vec!["nux-1".to_owned()]),
            nuxs: Some(vec![Nux {
                id: "nux-1".to_owned(),
                completed: true,
                data: None,
                expires_at: None,
            }]),
        }),
        Preferences::LabelersPref(LabelersPref {
            labelers: vec![LabelerPrefItem { did: did.clone() }],
        }),
        Preferences::PostInteractionSettingsPref(PostInteractionSettingsPref {
            threadgate_allow_rules: Some(vec![ThreadgateAllowRule::FollowerRule {}]),
            postgate_embedding_rules: Some(vec![PostgateEmbeddingRule::DisableRule {}]),
        }),
        Preferences::VerificationPrefs(VerificationPrefs {
            hide_badges: Some(false),
        }),
        Preferences::DeclaredAgePref(DeclaredAgePref {
            is_over_age13: Some(true),
            is_over_age16: Some(true),
            is_over_age18: Some(true),
        }),
        Preferences::LiveEventPreferences(LiveEventPreferences {
            hidden_feed_ids: Some(vec![]),
            hide_all_feeds: Some(false),
        }),
    ];
    assert_eq!(all_16_prefs.len(), 16);
    for pref in &all_16_prefs {
        pref.validate().expect("valid preference");
    }
    let prefs_out = GetPreferencesOutput {
        preferences: all_16_prefs,
    };
    let prefs_json = serde_json::to_string(&prefs_out).unwrap();
    assert_eq!(
        serde_json::from_str::<GetPreferencesOutput>(&prefs_json).unwrap(),
        prefs_out
    );

    // 5. Graph, Notification (all 13 reasons), Bookmark, Draft, Labeler, Unspecced, Video
    let list_rec = ListRecord {
        purpose: ListPurpose::ModList,
        name: "Spam Bots".to_owned(),
        description: Some("Known spam accounts".to_owned()),
        description_facets: None,
        avatar: None,
        labels: None,
        created_at: sample_dt(),
    };
    list_rec.validate().unwrap();

    let all_reasons = [
        NotificationReason::Like,
        NotificationReason::Repost,
        NotificationReason::Follow,
        NotificationReason::Mention,
        NotificationReason::Reply,
        NotificationReason::Quote,
        NotificationReason::StarterpackJoined,
        NotificationReason::Verified,
        NotificationReason::Unverified,
        NotificationReason::LikeViaRepost,
        NotificationReason::RepostViaRepost,
        NotificationReason::SubscribedPost,
        NotificationReason::ContactMatch,
    ];
    for reason in all_reasons {
        let j = serde_json::to_string(&reason).unwrap();
        assert_eq!(serde_json::from_str::<NotificationReason>(&j).unwrap(), reason);
    }

    let notif_decl = NotificationDeclarationRecord {
        allow_subscriptions: "followers".to_owned(),
    };
    notif_decl.validate().unwrap();

    let bm_view = BookmarkView {
        subject: strong.clone(),
        created_at: Some(sample_dt()),
        item: BookmarkItem::PostView(Box::new(sample_post_view())),
    };
    assert_eq!(
        serde_json::from_value::<BookmarkView>(serde_json::to_value(&bm_view).unwrap()).unwrap(),
        bm_view
    );

    let draft = Draft {
        device_id: Some("desktop-1".to_owned()),
        device_name: Some("macOS".to_owned()),
        posts: vec![DraftPost {
            text: "Draft thread post 1".to_owned(),
            ..Default::default()
        }],
        langs: Some(vec![Language::parse("en").unwrap()]),
        postgate_embedding_rules: None,
        threadgate_allow: None,
    };
    draft.validate().unwrap();

    let labeler_rec = LabelerServiceRecord {
        policies: LabelerPolicies {
            label_values: vec![LabelValue::Bot, LabelValue::Custom("ai-generated".to_owned())],
            label_value_definitions: Some(vec![LabelValueDefinition {
                identifier: "ai-generated".to_owned(),
                severity: "inform".to_owned(),
                blurs: "none".to_owned(),
                default_setting: Some("warn".to_owned()),
                adult_only: Some(false),
                locales: vec![LabelValueDefinitionStrings {
                    lang: Language::parse("en").unwrap(),
                    name: "AI Generated".to_owned(),
                    description: "Produced by an automated agent".to_owned(),
                }],
            }]),
        },
        labels: None,
        created_at: sample_dt(),
        reason_types: Some(vec![ModerationReasonType::ReasonMisleadingBot]),
        subject_types: Some(vec!["account".to_owned(), "record".to_owned()]),
        subject_collections: Some(vec![Nsid::parse("app.bsky.feed.post").unwrap()]),
    };
    labeler_rec.validate().unwrap();

    let trend = TrendView {
        topic: "atproto".to_owned(),
        display_name: "ATProto".to_owned(),
        link: "/search?q=atproto".to_owned(),
        started_at: sample_dt(),
        post_count: 1500,
        status: Some("hot".to_owned()),
        category: Some("tech".to_owned()),
        actors: vec![sample_profile_basic()],
    };
    assert_eq!(
        serde_json::from_value::<TrendView>(serde_json::to_value(&trend).unwrap()).unwrap(),
        trend
    );

    let job = JobStatus {
        job_id: "job-1".to_owned(),
        did,
        state: "JOB_STATE_COMPLETED".to_owned(),
        progress: Some(100),
        blob: Some(sample_blob("video/mp4", 42_000)),
        error: None,
        message: None,
    };
    job.validate().unwrap();
    let _ = sample_profile_view();
}

#[test]
fn tools_ozone_and_fabushi_bot_lexicons() {
    let mod_did = sample_did("mod12345678901234567890");
    let owner_did = sample_did("owner123456789012345678");
    let bot_did = sample_did("bot12345678901234567890");

    // 1. ALL 16 Ozone ModEvent variants roundtrip + validation
    let events = vec![
        ModEvent::Takedown(ModEventTakedown {
            comment: Some("spam".to_owned()),
            duration_in_hours: Some(24),
            ..Default::default()
        }),
        ModEvent::ReverseTakedown(ModEventReverseTakedown::default()),
        ModEvent::Comment(ModEventComment {
            comment: Some("watching".to_owned()),
            sticky: Some(true),
        }),
        ModEvent::Report(ModEventReport {
            comment: Some("bot disclosure".to_owned()),
            is_reporter_muted: Some(false),
            report_type: ModerationReasonType::ReasonMisleadingBot,
        }),
        ModEvent::Label(ModEventLabel {
            comment: Some("auto-label".to_owned()),
            create_label_vals: vec!["bot".to_owned()],
            negate_label_vals: vec![],
            duration_in_hours: None,
        }),
        ModEvent::Acknowledge(ModEventAcknowledge::default()),
        ModEvent::Escalate(ModEventEscalate::default()),
        ModEvent::Mute(ModEventMute {
            comment: None,
            duration_in_hours: 12,
        }),
        ModEvent::Unmute(ModEventUnmute::default()),
        ModEvent::MuteReporter(ModEventMuteReporter::default()),
        ModEvent::UnmuteReporter(ModEventUnmuteReporter::default()),
        ModEvent::Email(ModEventEmail {
            subject_line: "Account notice".to_owned(),
            content: Some("Please label your bot".to_owned()),
            comment: None,
            policies: None,
            is_delivered: Some(true),
        }),
        ModEvent::ResolveAppeal(ModEventResolveAppeal::default()),
        ModEvent::Divert(ModEventDivert::default()),
        ModEvent::Tag(ModEventTag {
            add: vec!["ai-reviewed".to_owned()],
            remove: vec![],
            comment: None,
        }),
        ModEvent::PriorityScore(ModEventPriorityScore {
            comment: Some("high priority".to_owned()),
            score: 85,
        }),
    ];
    assert_eq!(events.len(), 16);
    for event in &events {
        event.validate().expect("valid mod event");
        let json = serde_json::to_string(event).unwrap();
        assert_eq!(serde_json::from_str::<ModEvent>(&json).unwrap(), *event);
    }
    // Reject priority score > 100
    assert!(
        ModEvent::PriorityScore(ModEventPriorityScore {
            comment: None,
            score: 101
        })
        .validate()
        .is_err()
    );

    // 2. All 4 Ozone TeamRoles + GetCapabilitiesOutput
    for role in [
        TeamRole::RoleAdmin,
        TeamRole::RoleModerator,
        TeamRole::RoleTriage,
        TeamRole::RoleVerifier,
    ] {
        let j = serde_json::to_string(&role).unwrap();
        assert_eq!(serde_json::from_str::<TeamRole>(&j).unwrap(), role);
    }
    let caps = GetCapabilitiesOutput {
        appview: Some(ServiceConfig {
            url: Some("https://appview.example.com".to_owned()),
        }),
        pds: Some(ServiceConfig {
            url: Some("https://pds.example.com".to_owned()),
        }),
        blob_divert: None,
        chat: None,
        viewer: Some(ViewerConfig {
            role: Some(TeamRole::RoleModerator),
        }),
        verifier_did: Some(mod_did.clone()),
    };
    assert_eq!(
        serde_json::from_value::<GetCapabilitiesOutput>(serde_json::to_value(&caps).unwrap())
            .unwrap(),
        caps
    );

    // 3. app.fabushi.bot.declaration + app.fabushi.creation.item
    let mut decl = BotDeclaration::new(
        BotActorKind::HybridAgent,
        owner_did.clone(),
        BotAutonomyMode::Reactive,
        sample_dt(),
    );
    decl.bot_badge = Some("AI BOT".to_owned());
    decl.bot_model = Some("claude-sonnet".to_owned());
    decl.capabilities = vec!["reply".to_owned(), "create_book".to_owned()];
    decl.persona = Some("Helpful Rust & Bluesky assistant".to_owned());
    decl.creation_endpoints = vec!["https://connect.ombhrum.com/api/v1/creations".to_owned()];
    assert_eq!(decl.max_loop_hops, 5);
    assert_eq!(decl.cooldown_ms, 30_000);
    decl.validate().unwrap();
    let decl_json = serde_json::to_string(&decl).unwrap();
    assert!(decl_json.contains("\"$type\":\"app.fabushi.bot.declaration\""));
    assert_eq!(
        serde_json::from_str::<BotDeclaration>(&decl_json).unwrap(),
        decl
    );

    let mut bad_decl = decl.clone();
    bad_decl.persona = Some("x".repeat(3001));
    assert!(bad_decl.validate().is_err());

    let mut creation = CreationItem::new(
        CreationKind::Game,
        "Starfield Runner",
        bot_did.clone(),
        CreationReviewStatus::PendingReview,
        sample_dt(),
    );
    creation.owner_did = Some(owner_did);
    creation.bot_did = Some(bot_did);
    creation.summary = Some("Arcade HTML5 mini-game built with CreatorStudioBot".to_owned());
    creation.cover_blob = Some(sample_blob("image/png", 250_000));
    creation.artifact_blob = Some(sample_blob("application/zip", 1_500_000));
    creation.external_url = Some("https://connect.ombhrum.com/creations/starfield".to_owned());
    creation.tags = vec!["arcade".to_owned(), "indie".to_owned()];
    creation.metadata = Some(serde_json::json!({"version": "1.0.0"}));
    creation.validate().unwrap();

    let creation_json = serde_json::to_string(&creation).unwrap();
    assert!(creation_json.contains("\"$type\":\"app.fabushi.creation.item\""));
    assert_eq!(
        serde_json::from_str::<CreationItem>(&creation_json).unwrap(),
        creation
    );

    let mut bad_creation = creation.clone();
    bad_creation.cover_blob = Some(sample_blob("image/png", 2_000_001));
    assert!(bad_creation.validate().is_err());

    let minimal_creation: CreationItem = serde_json::from_value(serde_json::json!({
        "$type": "app.fabushi.creation.item",
        "kind": "music",
        "title": "Synth Track",
        "summary": "AI composed soundtrack",
        "createdAt": "2026-12-02T03:00:00.000Z"
    }))
    .unwrap();
    assert_eq!(minimal_creation.author_did, None);
    assert_eq!(minimal_creation.review_status, CreationReviewStatus::Draft);
    minimal_creation.validate().unwrap();
}
