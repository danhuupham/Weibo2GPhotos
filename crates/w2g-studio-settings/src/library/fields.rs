//! The displayed numeric/text fields are also the bilingual Settings search index.
use w2g_core::config_profiles::{ConfigDocument, split_comma_tokens};
use w2g_desktop::config_service::ConfigGroup;

pub(super) struct Descriptor {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) read: fn(&ConfigDocument) -> String,
    pub(super) write: fn(&mut ConfigDocument, &str) -> Result<(), ()>,
}

macro_rules! number {
    ($section:ident.$key:ident, $label:literal) => {
        Descriptor {
            id: stringify!($key),
            label: $label,
            read: |doc| doc.$section.$key.to_string(),
            write: |doc, raw| {
                doc.$section.$key = raw.trim().parse().map_err(|_| ())?;
                Ok(())
            },
        }
    };
}

pub(super) const fn descriptors(group: ConfigGroup) -> &'static [Descriptor] {
    match group {
        ConfigGroup::Performance => &[
            number!(runtime.download_ceiling, "Concurrent downloads"),
            number!(runtime.upload_ceiling, "Concurrent uploads"),
            number!(runtime.cpu_threads, "CPU threads"),
            number!(runtime.ready_pool_mb, "Ready queue (MiB)"),
            number!(discovery.wall_page_delay, "Page delay (seconds)"),
            Descriptor {
                id: "feed_group_id",
                label: "Feed group ID",
                read: |doc| doc.discovery.feed_group_id.clone(),
                write: |doc, raw| {
                    doc.discovery.feed_group_id = raw.trim().into();
                    Ok(())
                },
            },
        ],
        ConfigGroup::Photos => &[
            number!(screening.face_confidence_threshold, "Face confidence (0–1)"),
            number!(screening.min_face_ratio, "Minimum face ratio (0–1)"),
            number!(
                screening.multi_face_confidence_threshold,
                "Additional face confidence (0–1)"
            ),
            Descriptor {
                id: "aspect_ratios",
                label: "Aspect ratios separated by commas",
                read: |doc| doc.screening.aspect_ratios.join(", "),
                write: |doc, raw| {
                    doc.screening.aspect_ratios = split_comma_tokens(raw);
                    Ok(())
                },
            },
            number!(favorites.min_score, "Minimum favorite score (0–100)"),
        ],
        ConfigGroup::Duplicates => &[
            number!(phash.same_uid_threshold, "Same UID distance"),
            number!(phash.cross_uid_threshold, "Cross-UID distance"),
        ],
        ConfigGroup::Search => &[],
    }
}

pub(crate) fn labels(group: ConfigGroup) -> impl Iterator<Item = &'static str> {
    descriptors(group).iter().map(|field| field.label)
}
