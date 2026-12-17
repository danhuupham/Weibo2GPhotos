//! Identify a bounded top-level ISO-BMFF/QuickTime container without decoding its tracks.

pub(super) fn mime(mut bytes: &[u8]) -> Option<&'static str> {
    let first: &[u8; 4] = bytes.get(4..8)?.try_into().ok()?;
    let legacy_mov = matches!(first, b"mdat" | b"wide" | b"moov" | b"free" | b"skip");
    let mut brand = None;
    let mut movie = false;
    let mut media = false;
    while !bytes.is_empty() {
        let (kind, payload, rest) = box_parts(bytes)?;
        bytes = rest;
        match kind {
            b"ftyp" => {
                if brand.is_some() || payload.len() < 8 || !payload.len().is_multiple_of(4) {
                    return None;
                }
                brand = payload.first_chunk::<4>();
            }
            b"moov" => movie |= has_video_track(payload)?,
            b"mdat" => media |= !payload.is_empty(),
            _ => {}
        }
    }
    if !movie || !media {
        return None;
    }
    match brand {
        Some(b"qt  ") => Some("video/quicktime"),
        Some(
            b"avif" | b"avis" | b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"hevm"
            | b"hevs" | b"mif1" | b"msf1",
        ) => None,
        Some(_) => Some("video/mp4"),
        None if legacy_mov => Some("video/quicktime"),
        None => None,
    }
}

fn has_video_track(movie: &[u8]) -> Option<bool> {
    box_contains(movie, |kind, track| {
        if kind != b"trak" {
            return Some(false);
        }
        box_contains(track, |kind, media| {
            if kind != b"mdia" {
                return Some(false);
            }
            box_contains(media, |kind, handler| {
                Some(kind == b"hdlr" && handler.get(8..12) == Some(b"vide"))
            })
        })
    })
}

fn box_contains(
    mut bytes: &[u8],
    mut predicate: impl FnMut(&[u8; 4], &[u8]) -> Option<bool>,
) -> Option<bool> {
    let mut matched = false;
    while !bytes.is_empty() {
        let (kind, payload, rest) = box_parts(bytes)?;
        matched |= predicate(kind, payload)?;
        bytes = rest;
    }
    Some(matched)
}

fn box_parts(bytes: &[u8]) -> Option<(&[u8; 4], &[u8], &[u8])> {
    let (header, following) = bytes.split_first_chunk::<8>()?;
    let [size, kind] = header.as_chunks::<4>().0 else {
        return None;
    };
    let (box_size, header_len) = match u32::from_be_bytes(*size) {
        0 => (bytes.len(), header.len()),
        1 => {
            let large = u64::from_be_bytes(*following.first_chunk::<8>()?);
            (usize::try_from(large).ok()?, 16)
        }
        size => (usize::try_from(size).ok()?, header.len()),
    };
    let (whole, rest) = bytes.split_at_checked(box_size)?;
    Some((kind, whole.get(header_len..)?, rest))
}
