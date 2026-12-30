//! 多片段脱敏、按类别判定、流式扣留与 JSON 回填（docs/design/data-protection.md §3–§6）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use idoris_contracts::common::PrivacyClass;
use idoris_contracts::inspect::{FindingKind, InspectAction};

use super::redact::{
    RedactError, Redaction, RestoreError, RestoreFormat, RestoreTable, SegmentRedaction,
    StreamRestorer, json_escape, redact_segments,
};
use super::redact_tests::assert_all_partitions;
use super::{
    DEFAULT_MAX_INPUT_UTF16, EntityKind, InspectCtx, ScanStatus, Segment, SemanticHit,
    SemanticKind, inspect, inspect_segments,
};

const VALID_ID: &str = "11010519491231002X";
const BAD_CHECKSUM_ID: &str = "110105194912310021";
const CREDIT_CODE: &str = "91350100M000100Y43";
const BANK_CARD: &str = "6222021234567890128";

fn consenting() -> InspectCtx {
    InspectCtx {
        declared: PrivacyClass::Any,
        remote_allowed: true,
        redact_consent: true,
        max_input_utf16: DEFAULT_MAX_INPUT_UTF16,
    }
}

fn text(text: &str) -> Segment<'_> {
    Segment {
        text,
        replaceable: true,
    }
}

fn fixed(text: &str) -> Segment<'_> {
    Segment {
        text,
        replaceable: false,
    }
}

/// A fake L1 hit on the first occurrence of `needle`.
fn hit(segments: &[Segment<'_>], segment: usize, needle: &str, kind: SemanticKind) -> SemanticHit {
    let whole = segments[segment].text;
    let at = whole.find(needle).unwrap();
    SemanticHit {
        segment,
        start: whole[..at].encode_utf16().count(),
        length: needle.encode_utf16().count(),
        kind,
    }
}

fn run(
    segments: &[Segment<'_>],
    semantic: &[SemanticHit],
) -> Result<SegmentRedaction, RedactError> {
    let ctx = consenting();
    redact_segments(segments, &inspect_segments(segments, &ctx), semantic, &ctx)
}

fn view(redaction: &SegmentRedaction) -> Redaction {
    Redaction::from_table_for_test(Arc::clone(&redaction.table))
}

/// One person, `王小明`, as the only table entry.
fn person_table() -> SegmentRedaction {
    let segments = [text("联系王小明")];
    let hits = [hit(&segments, 0, "王小明", SemanticKind::Person)];
    run(&segments, &hits).unwrap()
}

#[test]
fn design_example_round_trips_without_using_every_placeholder() {
    let segments = [text(
        "王小明（手机 13800000000）代表青禾科技有限公司，希望改为按季度结算。",
    )];
    let hits = [
        hit(&segments, 0, "王小明", SemanticKind::Person),
        hit(&segments, 0, "青禾科技有限公司", SemanticKind::Organization),
    ];
    let r = run(&segments, &hits).unwrap();
    assert_eq!(
        r.texts,
        ["[PERSON_1]（手机 [CN_MOBILE_1]）代表[ORG_1]，希望改为按季度结算。"]
    );
    assert_eq!(r.table.placeholder_count(), 3);
    assert_eq!(
        r.table.kind_counts().into_iter().collect::<Vec<_>>(),
        [("cn_mobile", 1), ("organization", 1), ("person", 1)]
    );
    let reply = "可以。[ORG_1] 需在每季度末前提交申请，联系人 [PERSON_1]。";
    assert_eq!(
        view(&r).restore(reply).unwrap(),
        "可以。青禾科技有限公司 需在每季度末前提交申请，联系人 王小明。"
    );
    assert_all_partitions(&view(&r), reply, true);
}

#[test]
fn redactable_kinds_are_exactly_the_design_list() {
    use FindingKind::*;
    for (kind, redactable) in [
        (CnResidentId, false),
        (CnMobile, true),
        (BankCard, false),
        (CnUnifiedSocialCreditCode, false),
        (CnLicensePlate, true),
        (CnPassport, false),
        (HkIdentityCard, false),
        (HkMacauTravelPermit, false),
        (EmailAddress, true),
        (ApiKey, false),
        (PrivateKey, false),
        (HighEntropySecret, false),
        (CredentialPath, false),
        (InputLimitExceeded, false),
    ] {
        assert_eq!(EntityKind::Rule(kind).is_redactable(), redactable);
        assert_eq!(EntityKind::Rule(kind).as_str(), kind.as_str());
    }
    for (kind, name, redactable) in [
        (SemanticKind::Person, "person", true),
        (SemanticKind::Organization, "organization", true),
        (SemanticKind::Address, "address", true),
        (SemanticKind::Compensation, "compensation", false),
        (SemanticKind::Discipline, "discipline", false),
        (SemanticKind::MedicalRecord, "medical_record", false),
    ] {
        assert_eq!(EntityKind::Semantic(kind).is_redactable(), redactable);
        assert_eq!(EntityKind::Semantic(kind).as_str(), name);
    }
}

#[test]
fn always_blocked_kinds_block_even_with_consent() {
    for (value, kind) in [
        (VALID_ID, FindingKind::CnResidentId),
        (BAD_CHECKSUM_ID, FindingKind::CnResidentId),
        (CREDIT_CODE, FindingKind::CnUnifiedSocialCreditCode),
        (BANK_CARD, FindingKind::BankCard),
        ("sk-abcdefghijklmnopqrstuvwxyz123456", FindingKind::ApiKey),
    ] {
        // The phone alone would be redactable; the blocked kind decides.
        let input = format!("电话 13812345678，另有 {value} 。");
        let verdict = inspect(&input, &consenting());
        assert!(
            verdict.findings.iter().any(|f| f.kind == kind),
            "{verdict:?}"
        );
        assert_eq!(verdict.action, InspectAction::Block, "{kind:?}");
        assert_eq!(
            run(&[text("电话 13812345678"), text(value)], &[]).unwrap_err(),
            RedactError::AlwaysBlocked,
            "{kind:?}"
        );
    }
    for kind in [
        SemanticKind::Compensation,
        SemanticKind::Discipline,
        SemanticKind::MedicalRecord,
    ] {
        let segments = [text("某项内容")];
        assert_eq!(
            run(&segments, &[hit(&segments, 0, "内容", kind)]).unwrap_err(),
            RedactError::AlwaysBlocked
        );
    }
}

#[test]
fn one_table_numbers_values_across_segments_by_first_appearance() {
    let segments = [
        text("王小明和李四，电话 13987654321"),
        fixed("role"),
        text("李四转告王小明，电话 13812345678"),
        text("王小明收，13987654321"),
    ];
    // Deliberately unordered: numbering follows the request, not the hit list.
    let hits = [
        hit(&segments, 3, "王小明", SemanticKind::Person),
        hit(&segments, 2, "王小明", SemanticKind::Person),
        hit(&segments, 2, "李四", SemanticKind::Person),
        hit(&segments, 0, "李四", SemanticKind::Person),
        hit(&segments, 0, "王小明", SemanticKind::Person),
    ];
    let r = run(&segments, &hits).unwrap();
    assert_eq!(
        r.texts,
        [
            "[PERSON_1]和[PERSON_2]，电话 [CN_MOBILE_1]",
            "role",
            "[PERSON_2]转告[PERSON_1]，电话 [CN_MOBILE_2]",
            "[PERSON_1]收，[CN_MOBILE_1]",
        ]
    );
    assert_eq!(r.table.placeholder_count(), 4);
    assert_eq!(r.table.kind_counts()["person"], 2);
}

#[test]
fn hits_that_cannot_be_replaced_are_residual() {
    for segments in [
        [text("电话"), fixed("13812345678")],
        [fixed("a.b@example.com"), text("值")],
        // The same value is replaceable once and fixed once.
        [text("13812345678"), fixed("13812345678")],
    ] {
        assert_eq!(
            run(&segments, &[]).unwrap_err(),
            RedactError::ResidualFinding
        );
    }
    let segments = [fixed("王小明")];
    assert_eq!(
        run(
            &segments,
            &[hit(&segments, 0, "王小明", SemanticKind::Person)]
        )
        .unwrap_err(),
        RedactError::ResidualFinding
    );
}

#[test]
fn a_name_l1_marked_only_once_is_residual_elsewhere() {
    for other in [text("请王小明签字"), fixed("王小明")] {
        let segments = [text("联系王小明"), other];
        assert_eq!(
            run(
                &segments,
                &[hit(&segments, 0, "王小明", SemanticKind::Person)]
            )
            .unwrap_err(),
            RedactError::ResidualFinding
        );
    }
    // The marked name was swallowed by a longer merged region.
    let segments = [text("王小明的家在青石路 1 号"), text("王小明")];
    let hits = [
        hit(&segments, 0, "王小明", SemanticKind::Person),
        hit(
            &segments,
            0,
            "王小明的家在青石路 1 号",
            SemanticKind::Address,
        ),
    ];
    assert_eq!(
        run(&segments, &hits).unwrap_err(),
        RedactError::ResidualFinding
    );
}

#[test]
fn invalid_semantic_spans_are_errors() {
    let segments = [text("a🌊b"), text("")];
    for (segment, start, length) in [
        (0, 0, 0),
        (0, 0, 5),
        (0, 4, 1),
        (0, 0, 2), // ends inside the surrogate pair
        (0, 2, 1), // starts inside it
        (0, usize::MAX, 2),
        (1, 0, 1),
        (2, 0, 1),
    ] {
        let hit = SemanticHit {
            segment,
            start,
            length,
            kind: SemanticKind::Person,
        };
        // A wider valid hit must not hide the invalid one.
        let cover = SemanticHit {
            segment: 0,
            start: 0,
            length: 4,
            kind: SemanticKind::Person,
        };
        for hits in [vec![hit], vec![cover, hit]] {
            assert_eq!(
                run(&segments, &hits).unwrap_err(),
                RedactError::InvalidSpan,
                "{hit:?}"
            );
        }
    }
}

#[test]
fn overlapping_hits_merge_under_the_first_kind() {
    let segments = [text("寄到青石路 13812345678 收")];
    let hits = [hit(
        &segments,
        0,
        "青石路 13812345678",
        SemanticKind::Address,
    )];
    let r = run(&segments, &hits).unwrap();
    assert_eq!(r.texts, ["寄到[ADDRESS_1] 收"]);
    assert_eq!(
        view(&r).restore(&r.texts[0]).unwrap(),
        "寄到青石路 13812345678 收"
    );
}

#[test]
fn user_literals_in_any_segment_are_avoided_and_pass_through() {
    let segments = [
        text("联系王小明"),
        text("引用 [PERSON_1] 与 person 2"),
        fixed("[ORG_1]"),
    ];
    let hits = [hit(&segments, 0, "王小明", SemanticKind::Person)];
    let r = run(&segments, &hits).unwrap();
    assert_eq!(r.texts[0], "联系[PERSON_3]");
    assert_all_partitions(&view(&r), "[PERSON_1] [ORG_1] [PERSON_3]", true);
    assert_eq!(
        view(&r).restore("[PERSON_1] [ORG_1] [PERSON_3]").unwrap(),
        "[PERSON_1] [ORG_1] 王小明"
    );
}

#[test]
fn scan_maps_hits_and_separates_unscanned_input() {
    let ctx = consenting();
    let segments = [text("🌊"), text("电话 13812345678")];
    let scan = inspect_segments(&segments, &ctx);
    assert_eq!(scan.status, ScanStatus::Complete);
    assert_eq!(scan.response.action, InspectAction::Redact);
    assert_eq!(scan.hits.len(), 1);
    let span = scan.hits[0].span.unwrap();
    assert_eq!((span.segment, span.start, span.length), (1, 3, 11));
    assert_eq!(scan.kind_counts()["cn_mobile"], 1);

    // Values never merge across segments.
    let split = [text("1381234"), text("5678")];
    assert!(inspect_segments(&split, &ctx).hits.is_empty());

    // The limit counts the joined text, including one NUL per segment.
    let short = InspectCtx {
        max_input_utf16: 6,
        ..ctx
    };
    let fits = [text("ab"), text("cd")];
    assert_eq!(inspect_segments(&fits, &short).status, ScanStatus::Complete);
    let too_large = [text("ab"), text("cde")];
    let scan = inspect_segments(&too_large, &short);
    assert_eq!(scan.status, ScanStatus::InputTooLarge);
    assert_eq!(scan.response.action, InspectAction::Block);
    assert_eq!(
        redact_segments(&too_large, &scan, &[], &short).unwrap_err(),
        RedactError::NotRedactable
    );

    let opaque = [text("data:image/png;base64,AAAA"), text("13812345678")];
    let scan = inspect_segments(&opaque, &ctx);
    assert_eq!(scan.status, ScanStatus::OpaqueDataUrl);
    assert_eq!(scan.kind_counts()["cn_mobile"], 1);
    assert_eq!(run(&opaque, &[]).unwrap_err(), RedactError::NotRedactable);
}

#[test]
fn segment_redaction_needs_consent_and_an_open_context() {
    let segments = [text("联系王小明")];
    let hits = [hit(&segments, 0, "王小明", SemanticKind::Person)];
    for ctx in [
        InspectCtx {
            redact_consent: false,
            ..consenting()
        },
        InspectCtx {
            remote_allowed: false,
            ..consenting()
        },
        InspectCtx {
            declared: PrivacyClass::LocalOnly,
            ..consenting()
        },
    ] {
        let scan = inspect_segments(&segments, &ctx);
        assert_eq!(
            redact_segments(&segments, &scan, &hits, &ctx).unwrap_err(),
            RedactError::NotRedactable
        );
    }
}

/// Feeds `chunks`, returning everything emitted before the verdict.
fn drive(mut stream: StreamRestorer, chunks: &[&str]) -> (String, Result<(), RestoreError>) {
    let mut out = String::new();
    for chunk in chunks {
        match stream.push(chunk) {
            Ok(part) => out.push_str(&part),
            Err(error) => return (out, Err(error)),
        }
    }
    match stream.finish() {
        Ok(part) => {
            out.push_str(&part);
            (out, Ok(()))
        }
        Err(error) => (out, Err(error)),
    }
}

#[test]
fn no_fragment_of_a_mangled_name_is_emitted_before_the_error() {
    let r = person_table();
    for mangled in [
        "PERSON 1",
        "person-1",
        "PERSON_1",
        "Ｐerson＿１",
        "P E R S O N 。 1",
        "PERSON [1]",
    ] {
        let reply = format!("你好 {mangled} 再见");
        assert_all_partitions(&view(&r), &reply, false);
        let ends: Vec<_> = (0..=reply.len())
            .filter(|&at| reply.is_char_boundary(at))
            .collect();
        let chars: Vec<_> = ends.windows(2).map(|w| &reply[w[0]..w[1]]).collect();
        let mut partitions = vec![chars];
        for &a in &ends {
            for &b in ends.iter().filter(|&&b| b >= a) {
                partitions.push(vec![&reply[..a], &reply[a..b], &reply[b..]]);
            }
        }
        for chunks in partitions {
            let (out, verdict) = drive(r.table.stream(RestoreFormat::Text), &chunks);
            assert_eq!(verdict, Err(RestoreError::MangledPlaceholder));
            assert!("你好 ".starts_with(&out), "{out:?} from {chunks:?}");
        }
    }
}

#[test]
fn held_text_is_released_in_order_once_ruled_out() {
    let r = person_table();
    for reply in [
        "PERSON",
        "person, PERS PERPERSON x",
        "ppppeople 与 [PERSON_1] person [note] PERSON",
        "PERSON [PERSON_1] 1",
    ] {
        assert_all_partitions(&view(&r), reply, true);
        assert_eq!(
            view(&r).restore(reply).unwrap(),
            reply.replace("[PERSON_1]", "王小明")
        );
    }
    let mut stream = r.table.stream(RestoreFormat::Text);
    assert_eq!(stream.push("你好 PERSON ").unwrap(), "你好 ");
    assert_eq!(stream.push("x").unwrap(), "PERSON x");
}

#[test]
fn long_separator_runs_stay_bounded_and_still_fail() {
    let r = person_table();
    let mut stream = r.table.stream(RestoreFormat::Text);
    let mut fed = "PERSON".to_owned();
    let mut out = stream.push(&fed).unwrap();
    assert_eq!(out, "");
    for _ in 0..5_000 {
        out.push_str(&stream.push("－ ").unwrap());
        fed.push_str("－ ");
        assert!(fed.len() - out.len() <= 256, "held too much");
        assert!(fed.starts_with(&out));
    }
    assert_eq!(
        stream.push("1").unwrap_err(),
        RestoreError::MangledPlaceholder
    );

    let honest = format!("PERSON{}x", " ".repeat(10_000));
    assert_eq!(view(&r).restore(&honest).unwrap(), honest);
}

#[test]
fn lowercase_org_and_address_are_reserved_names() {
    let r = person_table();
    for reply in ["[org_1]", "[Address_7]"] {
        assert_eq!(
            view(&r).restore(reply).unwrap_err(),
            RestoreError::MangledPlaceholder
        );
    }
}

#[test]
fn json_restore_keeps_arguments_parseable() {
    let address = "青石路 \"1\" 号\\后门\n二楼\t\u{1}🌊";
    let segments = [text(address)];
    let hits = [hit(&segments, 0, address, SemanticKind::Address)];
    let r = run(&segments, &hits).unwrap();
    let arguments = r#"{"to":"[ADDRESS_1]","note":"寄 [ADDRESS_1] \"加急\""}"#;
    let ends: Vec<_> = (0..=arguments.len())
        .filter(|&at| arguments.is_char_boundary(at))
        .collect();
    for &at in &ends {
        let (out, verdict) = drive(
            r.table.stream(RestoreFormat::JsonString),
            &[&arguments[..at], &arguments[at..]],
        );
        verdict.unwrap();
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["to"], address);
        assert_eq!(value["note"], format!("寄 {address} \"加急\""));
    }
    // Plain text keeps the value verbatim.
    assert_eq!(view(&r).restore("[ADDRESS_1]").unwrap(), address);
}

#[test]
fn restorers_are_owned_sendable_and_independent() {
    fn assert_owned<T: Send + 'static>(_: &T) {}
    let table: Arc<RestoreTable> = person_table().table;
    let mut body = table.stream(RestoreFormat::Text);
    let mut arguments = table.stream(RestoreFormat::JsonString);
    drop(table);
    assert_owned(&body);
    assert_owned(&arguments);
    assert_eq!(body.push("[PERS").unwrap(), "");
    assert!(arguments.push("PERSON 1").is_err());
    assert_eq!(body.push("ON_1]").unwrap(), "王小明");
    assert_eq!(body.finish().unwrap(), "");
}

#[test]
fn debug_and_errors_never_print_content() {
    const SENTINEL: &str = "哨兵名甲乙";
    let segments = [text("联系哨兵名甲乙 13812345678")];
    let hits = [hit(&segments, 0, SENTINEL, SemanticKind::Person)];
    let scan = inspect_segments(&segments, &consenting());
    let r = run(&segments, &hits).unwrap();
    let mut printed = format!(
        "{:?} {scan:?} {hits:?} {r:?} {:?} {:?}",
        segments[0],
        r.table,
        view(&r)
    );
    assert!(!printed.contains("联系"), "{printed}");
    let twice = [text("哨兵名甲乙"), text("哨兵名甲乙")];
    let residual = run(&twice, &[hit(&twice, 0, SENTINEL, SemanticKind::Person)]).unwrap_err();
    printed.push_str(&format!("{residual} {residual:?}"));
    let mut stream = r.table.stream(RestoreFormat::Text);
    stream.push("哨兵名甲乙 [PERSON_1] PERSON").unwrap();
    let mangled = stream.push(" 1").unwrap_err();
    printed.push_str(&format!("{mangled} {mangled:?}"));
    for secret in [SENTINEL, "13812345678"] {
        assert!(!printed.contains(secret), "{printed}");
    }
}

#[test]
fn json_escape_matches_serde_json() {
    let value: String = (0..=0x100).filter_map(char::from_u32).collect();
    let quoted = serde_json::to_string(&value).unwrap();
    assert_eq!(json_escape(&value), quoted[1..quoted.len() - 1]);
}

#[test]
fn a_json_escaped_spelling_left_elsewhere_is_residual() {
    for (value, escaped) in [
        ("路\"1\" 号", r#"路\"1\" 号"#),
        (r"青石路\后门", r"青石路\\后门"),
        ("青石路\n二楼", r"青石路\n二楼"),
    ] {
        let body = format!("住 {value}");
        let arguments = format!(r#"{{"to":"{escaped}"}}"#);
        for other in [text(&arguments), fixed(&arguments)] {
            let segments = [text(&body), other];
            assert_eq!(
                run(
                    &segments,
                    &[hit(&segments, 0, value, SemanticKind::Address)]
                )
                .unwrap_err(),
                RedactError::ResidualFinding,
                "{value}"
            );
        }
    }
}

/// `[ORG_1]`, `[ADDRESS_1]` and `[PERSON_1]`.
fn three_kind_table() -> SegmentRedaction {
    let segments = [text("青禾公司的王小明在青石路")];
    let hits = [
        hit(&segments, 0, "青禾公司", SemanticKind::Organization),
        hit(&segments, 0, "王小明", SemanticKind::Person),
        hit(&segments, 0, "青石路", SemanticKind::Address),
    ];
    run(&segments, &hits).unwrap()
}

#[test]
fn bare_names_need_a_word_boundary_and_one_line() {
    let r = three_kind_table();
    for (reply, accepted) in [
        ("cyborg 1", true),
        ("borg_1", true),
        ("2org 1", true),
        ("ｂorg 1", true),
        ("见 https://who.org\n\n1. 第一点", true),
        ("Address:\n1. foo", true),
        ("Address:\r\n1. foo", true),
        ("[PERSON\n_1]", true),
        ("[ORG_1]\n1. foo", true),
        ("Address 1", false),
        ("org: 1", false),
        ("person_1", false),
        ("见 https://who.org 1", false),
        ("公司org 1", false),
        ("Address:\nAddress 1", false),
        ("cyborg org 1", false),
        ("[ORG_1]org 1", false),
        ("[Person_1]", false),
        ("[ORG_9]", false),
        ("x[ORG_9]", false),
    ] {
        assert_all_partitions(&view(&r), reply, accepted);
        if accepted {
            assert_eq!(
                view(&r).restore(reply).unwrap(),
                reply.replace("[ORG_1]", "青禾公司")
            );
        }
    }
}

#[test]
fn a_line_break_releases_held_text_at_once() {
    let r = three_kind_table();
    let mut stream = r.table.stream(RestoreFormat::Text);
    assert_eq!(stream.push("who.org").unwrap(), "who.");
    assert_eq!(stream.push("\n").unwrap(), "org\n");
    let mut stream = r.table.stream(RestoreFormat::JsonString);
    assert_eq!(stream.push(r"who.org\").unwrap(), "who.");
    assert_eq!(stream.push("n").unwrap(), r"org\n");
}

#[test]
fn json_escapes_are_boundaries_not_word_characters() {
    let r = three_kind_table();
    for (arguments, accepted) in [
        (r#"{"a":"who.org\n1. foo"}"#, true),
        (r#"{"a":"Address:\r\n1. foo"}"#, true),
        (r#"{"a":"cyborg 1"}"#, true),
        (r#"{"a":"\nPERSON 1"}"#, false),
        (r#"{"a":"\u738bPERSON 1"}"#, false),
        (r#"{"a":"\tperson_1"}"#, false),
        (r#"{"a":"[ORG_1]\nPERSON 1"}"#, false),
        // `\uXXXX` counts as the character it stands for.
        (r#"{"a":"\u005bPERSON_1\u005D"}"#, false),
        (r#"{"a":"[PERSON_\u0031]"}"#, false),
        (r#"{"a":"\u0050ERSON_1"}"#, false),
        (r#"{"a":"\u005bPERSON_9\u005d"}"#, false),
        (r#"{"a":"[EMAIL_\u0032]"}"#, false),
        // A name never spans two keys or values.
        (r#"{"person":1,"org":"1 st","address":["1"]}"#, true),
        (r#"{"a":"he said \"person\" 1"}"#, false),
        (r#"{"a":"cyb\u006Frg 1"}"#, true),
        (r#"{"a":"who.org\u000a1. foo"}"#, true),
        (r#"{"a":"\ud83c\udf0a [NOTE] \u738b"}"#, true),
    ] {
        let ends: Vec<_> = (0..=arguments.len()).collect();
        for &a in &ends {
            for &b in ends.iter().filter(|&&b| b >= a) {
                let chunks = [&arguments[..a], &arguments[a..b], &arguments[b..]];
                let (out, verdict) = drive(r.table.stream(RestoreFormat::JsonString), &chunks);
                assert_eq!(verdict.is_ok(), accepted, "{chunks:?}");
                if accepted {
                    assert_eq!(out, arguments);
                }
            }
        }
    }
}

#[test]
fn escaped_phone_redacts_the_whole_spelling_and_restores_verbatim() {
    let spelling = r"138\u0031\u0032345678";
    let html = "138&#49;&#x32;345678";
    let input = format!("🚗😀甲 {spelling} 乙 {html}");
    let r = run(&[text(&input)], &[]).unwrap();
    assert_eq!(r.texts, ["🚗😀甲 [CN_MOBILE_1] 乙 [CN_MOBILE_2]"]);
    assert!(!r.texts[0].contains("13812345678"), "{}", r.texts[0]);
    assert!(!r.texts[0].contains(spelling), "{}", r.texts[0]);
    assert_eq!(view(&r).restore("[CN_MOBILE_1]").unwrap(), spelling);
    assert_eq!(view(&r).restore("[CN_MOBILE_2]").unwrap(), html);
    assert_eq!(view(&r).restore(&r.texts[0]).unwrap(), input);
}

#[test]
fn lowercase_plate_redacts_and_restores_verbatim() {
    let input = "门口 🚗京a12345 停着";
    let r = run(&[text(input)], &[]).unwrap();
    assert_eq!(r.texts, ["门口 🚗[CN_LICENSE_PLATE_1] 停着"]);
    assert_eq!(
        view(&r).restore("[CN_LICENSE_PLATE_1]").unwrap(),
        "京a12345"
    );
    assert_eq!(view(&r).restore(&r.texts[0]).unwrap(), input);
}
