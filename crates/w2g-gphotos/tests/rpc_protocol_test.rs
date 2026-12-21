//! Protocol, Protobuf codec, mask-tree, and dedup key tests.

use sha2::{Digest, Sha256};

use w2g_gphotos::dedup::{calculate_sha1_hash, encode_sha1_base64, sha1_bytes_to_dedup_key};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::proto::{MAX_DEPTH, ProtoReader, ProtoWriter, SpecNode, WireKind};
use w2g_gphotos::rpc::protocol::{
    CommitItem, DEFAULT_ANDROID_API_VERSION, DEFAULT_CLIENT_VERSION_CODE, DEFAULT_DEVICE_MAKE,
    DEFAULT_DEVICE_MODEL, ScottyTicket, UPLOAD_TIMESTAMP_NANOS, UploadQuality,
    decode_batch_commit_upload_response, decode_commit_upload_response,
    decode_create_album_response, decode_find_remote_media_response, decode_library_page,
    decode_scotty_upload_response, encode_add_media_to_album_request,
    encode_batch_commit_upload_request, encode_create_album_request,
    encode_find_remote_media_request, encode_library_page_request, encode_library_state_request,
    encode_move_to_trash_request, encode_rename_album_request, encode_scotty_upload_response,
    encode_set_caption_request, encode_set_favorite_request, encode_set_favorites_request,
};

const AMBIGUOUS_MEDIA_KEY: &str = "AF1QipSyntheticExample001000000000000000000";

fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write as _;

    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[test]
fn library_state_request_matches_golden_sha256_vectors() {
    let cases = [
        (
            "",
            1177usize,
            "07fce76bf084918f3c90ba910254703104446abd67a60ca25e9af5d2fa9e9610",
        ),
        (
            "CAESFgoUChJzb21lLXJlc3VtZS10b2tlbg==",
            1213usize,
            "172fb4a14cd1b309e1e1ce0838383693163d45cac5d39f73edbca87fe42d0ae1",
        ),
        (
            "tok-123",
            1184usize,
            "f4daa1e5e2305d6dd88e22d1cb3bacacc1a0e2db55c2e732c67bf683be4acd40",
        ),
    ];
    for (token, expected_len, expected_sha256) in cases {
        let encoded = encode_library_state_request(token).expect("encode library state request");
        assert_eq!(encoded.len(), expected_len, "token={token}");
        assert_eq!(sha256_hex(&encoded), expected_sha256, "token={token}");
    }
}

#[test]
fn library_page_request_matches_golden_sha256_vectors() {
    let cases = [
        (
            "",
            1043usize,
            "63e292561954b030da2c3238ac4b27d95aa55c290ff32d975d3916e956e0e577",
        ),
        (
            "CAESFgoUChJzb21lLXJlc3VtZS10b2tlbg==",
            1079usize,
            "08881a8aa11cb76dfb8bc5a0cf7fcc30c3e71ec1f26db1d6b624ec932eb27120",
        ),
        (
            "tok-123",
            1050usize,
            "2b3ce6e9028c245093417ca1efd7b70f295d97faeea567d5d9351be6282b5250",
        ),
    ];
    for (token, expected_len, expected_sha256) in cases {
        let encoded = encode_library_page_request(token).expect("encode library page request");
        assert_eq!(encoded.len(), expected_len, "token={token}");
        assert_eq!(sha256_hex(&encoded), expected_sha256, "token={token}");
    }
}

#[test]
fn proto_reader_writer_checks_varint_overflow_depth_and_wire_errors() {
    // Field number 0 rejected on write and read
    let mut w = ProtoWriter::new();
    assert!(matches!(
        w.write_tag(0, WireKind::Varint),
        Err(RpcError::WireEncode(_))
    ));
    let mut r_zero = ProtoReader::new(&[0x00]);
    assert!(matches!(r_zero.read_tag(), Err(RpcError::WireDecode(_))));

    // Unsupported wire types (3, 4, 6, 7)
    for wire_bits in [3u8, 4, 6, 7] {
        let buf = [(1u8 << 3) | wire_bits];
        let mut r = ProtoReader::new(&buf);
        assert!(matches!(r.read_tag(), Err(RpcError::WireDecode(_))));
    }

    // Varint exceeding 10 bytes
    let eleven_bytes = [0x80u8; 11];
    let mut r_long = ProtoReader::new(&eleven_bytes);
    assert!(matches!(r_long.read_varint(), Err(RpcError::WireDecode(_))));

    // Varint overflowing 64 bits on 10th byte (> 0x01)
    let mut overflow_10 = [0x80u8; 10];
    overflow_10[9] = 0x02;
    let mut r_ovf = ProtoReader::new(&overflow_10);
    assert!(matches!(r_ovf.read_varint(), Err(RpcError::WireDecode(_))));

    // Valid u64::MAX varint (10th byte == 0x01)
    let mut max_varint = [0xFFu8; 10];
    max_varint[9] = 0x01;
    let mut r_max = ProtoReader::new(&max_varint);
    assert_eq!(r_max.read_varint().unwrap(), u64::MAX);

    // Truncated varint, fixed64, fixed32, and bytes
    assert!(matches!(
        ProtoReader::new(&[0x80]).read_varint(),
        Err(RpcError::WireDecode(_))
    ));
    assert!(matches!(
        ProtoReader::new(&[1, 2, 3]).read_fixed32(),
        Err(RpcError::WireDecode(_))
    ));
    assert!(matches!(
        ProtoReader::new(&[1, 2, 3, 4, 5]).read_fixed64(),
        Err(RpcError::WireDecode(_))
    ));
    assert!(matches!(
        ProtoReader::new(&[0x05, 0x01, 0x02]).read_bytes(),
        Err(RpcError::WireDecode(_))
    ));

    // MAX_DEPTH = 64 enforcement
    assert_max_depth_enforced();
    // SpecNode slice-order encoding (preserves explicit non-sorted field order!)
    assert_spec_node_order();
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper decodes synthetic wire bytes"
)]
fn assert_max_depth_enforced() {
    let mut nested = vec![0x08, 0x01]; // field 1 = 1
    for _ in 0..=MAX_DEPTH {
        let mut outer = ProtoWriter::new();
        outer.write_bytes(1, &nested).unwrap();
        nested = outer.into_bytes();
    }
    let mut cursor = ProtoReader::new(&nested);
    for _ in 0..MAX_DEPTH {
        let (f, wire) = cursor.read_tag().unwrap().unwrap();
        assert_eq!(f, 1);
        assert_eq!(wire, WireKind::Bytes);
        cursor = cursor.read_nested().unwrap();
    }
    let (f, wire) = cursor.read_tag().unwrap().unwrap();
    assert_eq!(f, 1);
    assert_eq!(wire, WireKind::Bytes);
    assert!(matches!(cursor.read_nested(), Err(RpcError::WireDecode(_))));
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper decodes synthetic wire bytes"
)]
fn assert_spec_node_order() {
    const SPEC: &[(u32, SpecNode)] = &[
        (5, SpecNode::Int(9)),
        (2, SpecNode::RepeatedInt(&[3, 1])),
        (1, SpecNode::Str("ok")),
        (4, SpecNode::Empty),
    ];
    let mut spec_w = ProtoWriter::new();
    spec_w.write_spec_fields(SPEC).unwrap();
    let mut sr = ProtoReader::new(spec_w.as_slice());
    assert_eq!(sr.read_tag().unwrap(), Some((5, WireKind::Varint)));
    assert_eq!(sr.read_i64().unwrap(), 9);
    assert_eq!(sr.read_tag().unwrap(), Some((2, WireKind::Varint)));
    assert_eq!(sr.read_i64().unwrap(), 3);
    assert_eq!(sr.read_tag().unwrap(), Some((2, WireKind::Varint)));
    assert_eq!(sr.read_i64().unwrap(), 1);
    assert_eq!(sr.read_tag().unwrap(), Some((1, WireKind::Bytes)));
    assert_eq!(sr.read_str().unwrap(), "ok");
    assert_eq!(sr.read_tag().unwrap(), Some((4, WireKind::Bytes)));
    assert_eq!(sr.read_bytes().unwrap(), b"");
    assert!(sr.is_eof());
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper decodes synthetic wire bytes"
)]
fn assert_single_commit_wire_layout(ticket: &ScottyTicket, session_blob: &[u8]) {
    let single_item = CommitItem {
        ticket: ticket.clone(),
        file_name: "u1-p1-i01.jpg".to_owned(),
        sha1_hash: vec![0xAA; 20],
        upload_timestamp: Some(1_700_000_000),
        caption: Some("Hello 🌸".to_owned()),
    };
    let single = encode_batch_commit_upload_request(
        std::slice::from_ref(&single_item),
        UploadQuality::Original,
        DEFAULT_DEVICE_MODEL,
        DEFAULT_DEVICE_MAKE,
        DEFAULT_ANDROID_API_VERSION,
    )
    .unwrap();
    let mut r = ProtoReader::new(&single);
    assert_eq!(r.read_tag().unwrap(), Some((1, WireKind::Bytes)));
    assert_single_commit_entry(r.read_nested().unwrap(), session_blob);

    assert_eq!(r.read_tag().unwrap(), Some((2, WireKind::Bytes)));
    let mut dev = r.read_nested().unwrap();
    assert_eq!(dev.read_tag().unwrap(), Some((3, WireKind::Bytes)));
    assert_eq!(dev.read_str().unwrap(), "Pixel XL");
    assert_eq!(dev.read_tag().unwrap(), Some((4, WireKind::Bytes)));
    assert_eq!(dev.read_str().unwrap(), "Google");
    assert_eq!(dev.read_tag().unwrap(), Some((5, WireKind::Varint)));
    assert_eq!(dev.read_i64().unwrap(), 28);

    assert_eq!(r.read_tag().unwrap(), Some((3, WireKind::Bytes)));
    assert_eq!(r.read_bytes().unwrap(), &[1, 3]);
    assert!(r.is_eof());
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper decodes synthetic wire bytes"
)]
fn assert_single_commit_entry(mut entry: ProtoReader<'_>, session_blob: &[u8]) {
    assert_eq!(entry.read_tag().unwrap(), Some((1, WireKind::Bytes)));
    let mut tk = entry.read_nested().unwrap();
    assert_eq!(tk.read_tag().unwrap(), Some((1, WireKind::Varint)));
    assert_eq!(tk.read_i64().unwrap(), 42);
    assert_eq!(tk.read_tag().unwrap(), Some((2, WireKind::Bytes)));
    assert_eq!(tk.read_bytes().unwrap(), session_blob);
    assert_eq!(entry.read_tag().unwrap(), Some((2, WireKind::Bytes)));
    assert_eq!(entry.read_str().unwrap(), "u1-p1-i01.jpg");
    assert_eq!(entry.read_tag().unwrap(), Some((3, WireKind::Bytes)));
    assert_eq!(entry.read_bytes().unwrap(), &[0xAA; 20]);
    assert_eq!(entry.read_tag().unwrap(), Some((4, WireKind::Bytes)));
    let mut ts = entry.read_nested().unwrap();
    assert_eq!(ts.read_tag().unwrap(), Some((1, WireKind::Varint)));
    assert_eq!(ts.read_i64().unwrap(), 1_700_000_000);
    assert_eq!(ts.read_tag().unwrap(), Some((2, WireKind::Varint)));
    assert_eq!(ts.read_i64().unwrap(), UPLOAD_TIMESTAMP_NANOS);
    assert_eq!(entry.read_tag().unwrap(), Some((7, WireKind::Varint)));
    assert_eq!(entry.read_i64().unwrap(), 3);
    assert_eq!(entry.read_tag().unwrap(), Some((10, WireKind::Varint)));
    assert_eq!(entry.read_i64().unwrap(), 1);
    assert_eq!(entry.read_tag().unwrap(), Some((20, WireKind::Bytes)));
    assert_eq!(entry.read_str().unwrap(), "Hello 🌸");
}

#[expect(
    clippy::unwrap_used,
    reason = "test helper decodes synthetic wire bytes"
)]
fn assert_batch_commit_captions_and_responses(ticket: ScottyTicket) {
    let batch = encode_batch_commit_upload_request(
        &[
            CommitItem {
                ticket: ticket.clone(),
                file_name: "a.jpg".to_owned(),
                sha1_hash: vec![1; 20],
                upload_timestamp: Some(100),
                caption: Some("Desc".to_owned()),
            },
            CommitItem {
                ticket,
                file_name: "b.jpg".to_owned(),
                sha1_hash: vec![2; 20],
                upload_timestamp: Some(101),
                caption: Some(String::new()),
            },
        ],
        UploadQuality::Saver,
        DEFAULT_DEVICE_MODEL,
        DEFAULT_DEVICE_MAKE,
        DEFAULT_ANDROID_API_VERSION,
    )
    .unwrap();
    let mut br = ProtoReader::new(&batch);
    let mut seen_captions = Vec::new();
    while let Some((f, w)) = br.read_tag().unwrap() {
        if f == 1 {
            assert_eq!(w, WireKind::Bytes);
            let mut er = br.read_nested().unwrap();
            let mut cap = None;
            while let Some((ef, ew)) = er.read_tag().unwrap() {
                if ef == 20 {
                    cap = Some(er.read_str().unwrap());
                } else {
                    er.skip_field(ew).unwrap();
                }
            }
            seen_captions.push(cap);
        } else {
            br.skip_field(w).unwrap();
        }
    }
    assert_eq!(seen_captions, vec![Some("Desc".to_owned()), None]);

    let mut single_resp_w = ProtoWriter::new();
    single_resp_w
        .write_message(1, |f1| {
            f1.write_message(3, |f3| f3.write_str(1, AMBIGUOUS_MEDIA_KEY))
        })
        .unwrap();
    assert_eq!(
        decode_commit_upload_response(single_resp_w.as_slice()).unwrap(),
        AMBIGUOUS_MEDIA_KEY
    );
    assert!(matches!(
        decode_commit_upload_response(&[]),
        Err(RpcError::UploadRejected(_))
    ));

    let mut batch_resp_w = ProtoWriter::new();
    batch_resp_w
        .write_message(1, |f1| {
            f1.write_message(3, |f3| f3.write_str(1, AMBIGUOUS_MEDIA_KEY))
        })
        .unwrap();
    batch_resp_w.write_empty_message(1).unwrap();
    let batch_keys = decode_batch_commit_upload_response(batch_resp_w.as_slice(), 2).unwrap();
    assert_eq!(batch_keys, vec![Some(AMBIGUOUS_MEDIA_KEY.to_owned()), None]);
    assert!(matches!(
        decode_batch_commit_upload_response(batch_resp_w.as_slice(), 3),
        Err(RpcError::BatchCommitCountMismatch {
            expected: 3,
            actual: 2
        })
    ));
}

#[test]
fn scotty_ticket_and_commit_roundtrip_preserve_opaque_bytes_and_metadata() {
    let session_blob = vec![0x08, 0x26]; // looks like valid protobuf varint, must stay opaque
    let ticket = ScottyTicket {
        status: 42,
        session_token: session_blob.clone(),
        ..ScottyTicket::default()
    };
    let wire = encode_scotty_upload_response(&ticket).unwrap();
    let decoded_ticket = decode_scotty_upload_response(&wire).unwrap();
    assert_eq!(decoded_ticket.status, ticket.status);
    assert_eq!(decoded_ticket.session_token, ticket.session_token);
    assert_eq!(decoded_ticket.raw, wire);
    assert_eq!(
        encode_scotty_upload_response(&decoded_ticket).unwrap(),
        wire
    );

    assert!(matches!(
        decode_scotty_upload_response(&[]),
        Err(RpcError::UploadRejected(_))
    ));
    assert!(matches!(
        decode_scotty_upload_response(&[0x10, 0x01]),
        Err(RpcError::WireDecode(_))
    ));
    assert!(matches!(
        decode_scotty_upload_response(b"\x0a\x03abc"),
        Err(RpcError::WireDecode(_))
    ));

    assert_single_commit_wire_layout(&ticket, &session_blob);
    assert_batch_commit_captions_and_responses(ticket);
}

#[test]
fn create_empty_album_sends_only_title_and_mode_two() {
    let request = encode_create_album_request(
        "Album",
        &[],
        1_700_000_000,
        DEFAULT_DEVICE_MODEL,
        DEFAULT_DEVICE_MAKE,
        DEFAULT_ANDROID_API_VERSION,
    )
    .unwrap();
    let mut expected = ProtoWriter::new();
    expected.write_str(1, "Album").unwrap();
    expected.write_int(3, 2).unwrap();
    assert_eq!(request, expected.as_slice());
}

#[test]
fn rpc_encoders_and_decoders_handle_ambiguous_keys_and_all_mutations() {
    // find_remote_media
    let find_req = encode_find_remote_media_request(&[0x11; 20]).unwrap();
    assert_ne!(find_req, Vec::<u8>::new());
    let mut find_resp = ProtoWriter::new();
    find_resp
        .write_message(1, |r1| {
            r1.write_message(2, |r2| {
                r2.write_message(2, |r3| r3.write_str(1, AMBIGUOUS_MEDIA_KEY))
            })
        })
        .unwrap();
    assert_eq!(
        decode_find_remote_media_response(find_resp.as_slice()).unwrap(),
        Some(AMBIGUOUS_MEDIA_KEY.to_owned())
    );
    assert_eq!(decode_find_remote_media_response(&[]).unwrap(), None);

    // create_album
    let create_req = encode_create_album_request(
        "Album",
        &[AMBIGUOUS_MEDIA_KEY.to_owned()],
        1_700_000_000,
        DEFAULT_DEVICE_MODEL,
        DEFAULT_DEVICE_MAKE,
        DEFAULT_ANDROID_API_VERSION,
    )
    .unwrap();
    let mut reader = ProtoReader::new(&create_req);
    assert_eq!(reader.read_tag().unwrap(), Some((1, WireKind::Bytes)));
    assert_eq!(reader.read_bytes().unwrap(), b"Album");
    assert_eq!(reader.read_tag().unwrap(), Some((2, WireKind::Varint)));
    assert_eq!(reader.read_i64().unwrap(), 1_700_000_000);
    assert_eq!(reader.read_tag().unwrap(), Some((3, WireKind::Varint)));
    assert_eq!(reader.read_i64().unwrap(), 1);
    assert_eq!(reader.read_tag().unwrap(), Some((4, WireKind::Bytes)));
    let mut create_resp = ProtoWriter::new();
    create_resp
        .write_message(1, |f1| f1.write_str(1, AMBIGUOUS_MEDIA_KEY))
        .unwrap();
    assert_eq!(
        decode_create_album_response(create_resp.as_slice()).unwrap(),
        AMBIGUOUS_MEDIA_KEY
    );
    assert!(matches!(
        decode_create_album_response(&[]),
        Err(RpcError::Other(_))
    ));

    // add_media_to_album, set_caption, set_favorite, set_favorites, move_to_trash
    assert_ne!(
        encode_add_media_to_album_request(
            "alb_1",
            &["mk_1".to_owned()],
            1_700_000_000,
            DEFAULT_DEVICE_MODEL,
            DEFAULT_DEVICE_MAKE,
            DEFAULT_ANDROID_API_VERSION,
        )
        .unwrap(),
        Vec::<u8>::new()
    );
    // rename_album: field 1 = album key, field 2 = new title, field 3 = constant 1 (tag 0x18, value 1)
    let rename_req = encode_rename_album_request("alb_1", "New Title").unwrap();
    assert!(rename_req.windows(5).any(|w| w == b"alb_1"));
    assert!(rename_req.windows(9).any(|w| w == b"New Title"));
    assert!(rename_req.windows(2).any(|w| w == [0x18, 0x01]));
    let cap_req = encode_set_caption_request("DK1", "Caption 🌸").unwrap();
    assert!(cap_req.windows(3).any(|w| w == b"DK1"));
    assert_ne!(
        encode_set_favorite_request("DK1", true).unwrap(),
        Vec::<u8>::new()
    );
    assert_ne!(
        encode_set_favorites_request(&["DK1".to_owned(), "DK2".to_owned()], false).unwrap(),
        Vec::<u8>::new()
    );
    assert_ne!(
        encode_move_to_trash_request(
            &["DK1".to_owned()],
            DEFAULT_CLIENT_VERSION_CODE,
            DEFAULT_ANDROID_API_VERSION,
        )
        .unwrap(),
        Vec::<u8>::new()
    );
}

#[test]
fn decode_library_page_handles_ambiguous_sha1_keys_and_fallbacks() {
    let ambiguous_sha1: Vec<u8> = [0x08u8, 0x01].repeat(10);

    let mut w = ProtoWriter::new();
    w.write_message(1, |root| {
        root.write_str(1, AMBIGUOUS_MEDIA_KEY)?;
        // Item 0: ambiguous keys + sha1 fallback + unknown fields
        root.write_message(2, |item| {
            item.write_str(1, AMBIGUOUS_MEDIA_KEY)?;
            item.write_message(2, |d2| {
                d2.write_str(3, "Caption with key")?;
                d2.write_str(4, AMBIGUOUS_MEDIA_KEY)?;
                d2.write_message(13, |f13| f13.write_bytes(1, &ambiguous_sha1))?;
                d2.write_message(38, |f38| {
                    f38.write_str(1, AMBIGUOUS_MEDIA_KEY)?;
                    f38.write_str(2, "Nested caption")
                })
            })
        })?;
        // Item 1: explicit dedup_container field 10 + missing file_name fallback
        root.write_message(2, |item| {
            item.write_str(1, "AF1QipSecondPhoto")?;
            item.write_message(2, |d2| {
                d2.write_message(21, |d21| d21.write_str(10, "DK_TEN"))
            })
        })?;
        // Item 2: missing photo_id -> skipped without error
        root.write_message(2, |item| {
            item.write_message(2, |d2| d2.write_str(4, "orphan.jpg"))
        })?;
        // Album 0 & Album 1
        root.write_message(3, |alb| {
            alb.write_str(1, AMBIGUOUS_MEDIA_KEY)?;
            alb.write_message(2, |body| {
                body.write_str(5, AMBIGUOUS_MEDIA_KEY)?;
                body.write_message(17, |f17| f17.write_str(1, AMBIGUOUS_MEDIA_KEY))
            })
        })?;
        root.write_message(3, |alb| {
            alb.write_str(1, "AF1QipSecondAlbum")?;
            alb.write_message(2, |body| {
                body.write_str(5, "Second Album")?;
                body.write_message(17, |f17| f17.write_str(1, "AF1QipCoverTwo"))
            })
        })
    })
    .unwrap();

    let page = decode_library_page(w.as_slice()).unwrap();
    let expected_dedup = sha1_bytes_to_dedup_key(&ambiguous_sha1);

    assert_eq!(page.resume_token, AMBIGUOUS_MEDIA_KEY);
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].photo_id, AMBIGUOUS_MEDIA_KEY);
    assert_eq!(page.items[0].file_name, AMBIGUOUS_MEDIA_KEY);
    assert_eq!(page.items[0].dedup_key, expected_dedup);
    assert_eq!(page.items[1].photo_id, "AF1QipSecondPhoto");
    assert_eq!(page.items[1].file_name, "AF1QipSecondPhoto.bin");
    assert_eq!(page.items[1].dedup_key, "DK_TEN");

    assert_eq!(page.albums.len(), 2);
    assert_eq!(page.albums[0].album_id, AMBIGUOUS_MEDIA_KEY);
    assert_eq!(page.albums[0].title, AMBIGUOUS_MEDIA_KEY);
    assert_eq!(
        page.albums[0].cover_photo_id.as_deref(),
        Some(AMBIGUOUS_MEDIA_KEY)
    );
    assert_eq!(page.albums[1].album_id, "AF1QipSecondAlbum");
    assert_eq!(page.albums[1].title, "Second Album");
    assert_eq!(
        page.albums[1].cover_photo_id.as_deref(),
        Some("AF1QipCoverTwo")
    );
}

#[test]
fn sha1_bytes_to_dedup_key_matches_vectors() {
    let digest = vec![0x01u8; 20];
    let key = sha1_bytes_to_dedup_key(&digest);
    assert_eq!(key, "AQEBAQEBAQEBAQEBAQEBAQEBAQE");

    let seq: Vec<u8> = (0u8..20).collect();
    let seq_key = sha1_bytes_to_dedup_key(&seq);
    assert!(!seq_key.contains('+'));
    assert!(!seq_key.contains('/'));
    assert!(!seq_key.contains('='));

    let (raw, b64_calc) = calculate_sha1_hash(b"hello");
    assert_eq!(raw.len(), 20);
    assert_eq!(encode_sha1_base64(&raw), b64_calc);
    assert_eq!(sha1_bytes_to_dedup_key(&[]), "");
    assert_eq!(sha1_bytes_to_dedup_key(&[0x01, 0x02, 0x03]), "AQID");
}

#[test]
fn scotty_ticket_raw_wire_passthrough_preserves_omitted_status_and_unknown_fields() {
    let mut raw_w = ProtoWriter::new();
    raw_w.write_bytes(2, b"sess-opaque").unwrap();
    raw_w.write_str(3, "unknown-field-3").unwrap();
    let raw_ticket_bytes = raw_w.into_bytes();

    let decoded = decode_scotty_upload_response(&raw_ticket_bytes).unwrap();
    assert_eq!(decoded.status, 0);
    assert_eq!(decoded.session_token, b"sess-opaque");
    assert_eq!(decoded.raw, raw_ticket_bytes);

    let commit_item = CommitItem {
        ticket: decoded,
        file_name: "p.jpg".to_owned(),
        sha1_hash: vec![0x55; 20],
        upload_timestamp: Some(1_700_000_000),
        caption: None,
    };
    let commit = encode_batch_commit_upload_request(
        std::slice::from_ref(&commit_item),
        UploadQuality::Original,
        DEFAULT_DEVICE_MODEL,
        DEFAULT_DEVICE_MAKE,
        DEFAULT_ANDROID_API_VERSION,
    )
    .unwrap();
    let mut r = ProtoReader::new(&commit);
    assert_eq!(r.read_tag().unwrap(), Some((1, WireKind::Bytes)));
    let mut entry = r.read_nested().unwrap();
    assert_eq!(entry.read_tag().unwrap(), Some((1, WireKind::Bytes)));
    assert_eq!(entry.read_bytes().unwrap(), raw_ticket_bytes.as_slice());
}

#[test]
fn batch_commit_and_find_remote_media_reject_missing_or_empty_keys() {
    let mut batch_resp = ProtoWriter::new();
    batch_resp
        .write_message(1, |f1| f1.write_int(2, 3))
        .unwrap();
    batch_resp
        .write_message(1, |f1| {
            f1.write_message(3, |f3| f3.write_str(1, "mk_valid"))
        })
        .unwrap();
    let decoded = decode_batch_commit_upload_response(batch_resp.as_slice(), 2).unwrap();
    assert_eq!(decoded, vec![None, Some("mk_valid".to_owned())]);

    let mut empty_find_resp = ProtoWriter::new();
    empty_find_resp
        .write_message(1, |r1| {
            r1.write_message(2, |r2| r2.write_message(2, |r3| r3.write_str(1, "")))
        })
        .unwrap();
    assert_eq!(
        decode_find_remote_media_response(empty_find_resp.as_slice()).unwrap(),
        None
    );
}

#[test]
fn decode_media_item_falls_back_to_sha1_on_nested_non_bytes_or_repeated_dedup() {
    let sha1_a = vec![0x12u8; 20];
    let sha1_b = vec![0x34u8; 20];
    let sha1_c = vec![0x56u8; 20];
    let sha1_d = vec![0x78u8; 20];

    let mut w = ProtoWriter::new();
    w.write_message(1, |root| {
        // Case 1: d2.21 has {1: {1: 1}} nested submessage (contains control bytes 0x08, 0x01)
        root.write_message(2, |item| {
            item.write_str(1, "P_NESTED_1")?;
            item.write_message(2, |d2| {
                d2.write_message(13, |f13| f13.write_bytes(1, &sha1_a))?;
                d2.write_message(21, |d21| d21.write_message(1, |sub| sub.write_int(1, 1)))
            })
        })?;
        // Case 2: d2.21 has {5: {3: {}}, 6: {}}
        root.write_message(2, |item| {
            item.write_str(1, "P_NESTED_56")?;
            item.write_message(2, |d2| {
                d2.write_message(13, |f13| f13.write_bytes(1, &sha1_b))?;
                d2.write_message(21, |d21| {
                    d21.write_message(5, |f5| f5.write_empty_message(3))?;
                    d21.write_empty_message(6)
                })
            })
        })?;
        // Case 3: d2.21 has non-Bytes wire type (Varint)
        root.write_message(2, |item| {
            item.write_str(1, "P_NON_BYTES")?;
            item.write_message(2, |d2| {
                d2.write_message(13, |f13| f13.write_bytes(1, &sha1_c))?;
                d2.write_int(21, 99)
            })
        })?;
        // Case 4: d2.21 has repeated empty field 1
        root.write_message(2, |item| {
            item.write_str(1, "P_REPEATED_1")?;
            item.write_message(2, |d2| {
                d2.write_message(13, |f13| f13.write_bytes(1, &sha1_d))?;
                d2.write_message(21, |d21| {
                    d21.write_str(1, "")?;
                    d21.write_str(1, "")
                })
            })
        })
    })
    .unwrap();

    let page = decode_library_page(w.as_slice()).unwrap();
    assert_eq!(page.items.len(), 4);
    assert_eq!(page.items[0].dedup_key, sha1_bytes_to_dedup_key(&sha1_a));
    assert_eq!(page.items[1].dedup_key, sha1_bytes_to_dedup_key(&sha1_b));
    assert_eq!(page.items[2].dedup_key, sha1_bytes_to_dedup_key(&sha1_c));
    assert_eq!(page.items[3].dedup_key, sha1_bytes_to_dedup_key(&sha1_d));
}

#[test]
fn dedup_container_numeric_field_does_not_shadow_string_key() {
    let mut w = ProtoWriter::new();
    w.write_message(1, |root| {
        root.write_message(2, |item| {
            item.write_str(1, "P_NUMERIC_SHADOW")?;
            item.write_message(2, |d2| {
                d2.write_message(21, |c| {
                    c.write_int(1, 99)?;
                    c.write_str(10, "REAL_DEDUP_KEY")
                })
            })
        })
    })
    .unwrap();

    let page = decode_library_page(w.as_slice()).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].dedup_key, "REAL_DEDUP_KEY");
}

#[test]
fn dedup_container_fixed_width_fields_do_not_shadow_string_key() {
    let mut container = Vec::new();
    container.push(0x09); // field 1, wire type 1 (fixed64)
    container.extend_from_slice(&123_456_u64.to_le_bytes());
    container.push(0x0d); // field 1, wire type 5 (fixed32)
    container.extend_from_slice(&7_890_u32.to_le_bytes());

    let mut w = ProtoWriter::new();
    w.write_message(1, |root| {
        root.write_message(2, |item| {
            item.write_str(1, "P_FIXED_SHADOW")?;
            item.write_message(2, |d2| {
                d2.write_bytes(21, &container)?;
                d2.write_message(21, |c| c.write_str(10, "FIXED_SAFE_KEY"))
            })
        })
    })
    .unwrap();

    let page = decode_library_page(w.as_slice()).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].dedup_key, "FIXED_SAFE_KEY");
}

#[test]
fn library_page_without_root_is_an_error_not_an_empty_page() {
    let err = decode_library_page(&[]).unwrap_err();
    assert!(matches!(
        err,
        RpcError::WireDecode(ref msg)
            if msg == "Library page response missing root message"
    ));
}
