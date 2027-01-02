use crate::state::TimerField;
use crate::{
    DEFAULT_FONT_LABEL, INCLUDE_ARCHIVE_LABEL, RESET_STYLE_LABEL, WATCH_CHECK_LABEL,
    WINDOW_SIZE_HINT,
};
use gpui_component::setting::SelectIndex;
use w2g_core::text::vietnamese_fold;
use w2g_desktop::config_service::ConfigGroup;
use w2g_studio_core::appearance::all_variant_names;
use w2g_studio_core::preferences::{Language, Style};
use w2g_studio_core::route::SettingsSection as Section;

pub(super) trait SectionExt {
    fn style_changes(self, original: &Style, preview: &Style) -> Option<Style>;
    fn index(self) -> SelectIndex;
    fn keywords(self) -> [gpui::SharedString; 2];
    fn search_terms(self) -> String;
    fn search_score(self, query: &str) -> Option<(bool, usize, usize)>;
}

impl SectionExt for Section {
    fn style_changes(self, original: &Style, preview: &Style) -> Option<Style> {
        (self == Self::Appearance && preview != original).then(|| preview.clone())
    }

    fn index(self) -> SelectIndex {
        SelectIndex {
            page_ix: Section::ALL
                .iter()
                .position(|item| *item == self)
                .expect("registered settings page"),
            group_ix: None,
        }
    }

    // Keep each draft's controls, warnings and actions together when filtering.
    fn keywords(self) -> [gpui::SharedString; 2] {
        static KEYWORDS: std::sync::LazyLock<[[gpui::SharedString; 2]; Section::ALL.len()]> =
            std::sync::LazyLock::new(|| {
                Section::ALL.map(|section| {
                    let terms = section.search_terms();
                    // Let users omit the ampersand when searching for a page title.
                    let folded = vietnamese_fold(&terms).replace(" & ", " ");
                    [terms.into(), folded.into()]
                })
            });
        KEYWORDS[self.index().page_ix].clone()
    }

    fn search_terms(self) -> String {
        let terms = match self {
            Self::General => {
                "General startup window tray sign in close to tray Windows login launch khởi động cửa sổ khay chung"
            }
            Self::Connections => {
                "Accounts Connections Weibo Google Photos account cookie keyring credential login authentication token QR scan Embedded Setup oauth_token \
                 Kết nối tài khoản đăng nhập kho khóa hệ điều hành mã quét QR"
            }
            Self::Appearance => {
                "Appearance & accessibility font text size theme color scheme accessibility \
                 reduce motion light dark system reset defaults language locale Vietnamese \
                 Giao diện và trợ năng phông chữ cỡ chữ chủ đề chế độ màu giảm chuyển động \
                 sáng tối hệ thống đặt lại mặc định ngôn ngữ tiếng Anh"
            }
            Self::Schedule => {
                "Sync & schedules scheduled cleanup mode archive trash interval hours times live feed watch minutes chế độ dọn dẹp \
                 save schedule Đồng bộ và lịch chạy dọn dẹp định kỳ hẹn giờ \
                 theo dõi bảng tin phút lưu lịch"
            }
            Self::Library(ConfigGroup::Performance) => {
                "runtime inference_device WebGPU GPU CPU YuNet face screening portrait device thiết bị nhận diện khuôn mặt discovery download_ceiling upload_ceiling cpu_threads ready_pool_mb wall_page_delay feed_discovery feed_group_id tải lên tải xuống bộ nhớ bảng tin"
            }
            Self::Library(ConfigGroup::Photos) => {
                "screening mode faces only có khuôn mặt portrait all_photos face_confidence_threshold min_face_ratio solo_only multi_face_confidence_threshold enable_aspect_ratio_filter aspect_ratios favorites best_photos min_score metadata Weibo lọc ảnh chân dung tỷ lệ yêu thích chú thích"
            }
            Self::Library(ConfigGroup::Duplicates) => {
                "phash same_uid_threshold cross_uid_threshold same_uid_overrides replaced duplicates trash chống trùng ngưỡng ảnh trùng bị thay thế thùng rác"
            }
            Self::Library(ConfigGroup::Search) => {
                "search_trash search rules Trash rules cleanup thùng rác collections keywords album filters từ khóa bộ sưu tập loại trừ"
            }
            Self::Storage => {
                "Storage local files paths database SQLite diagnostics photo history \
                 Advanced configuration file config.toml \
                 Lưu trữ cơ sở dữ liệu trên máy chẩn đoán nâng cao tệp cấu hình"
            }
        };
        let commands: &[&str] = match self {
            Self::General => &[
                "Startup and window",
                "Start in the tray when I sign in to Windows",
                "Keep Studio in the tray when I close the window",
                "Save changes",
            ],
            Self::Connections => &[
                "Sign in with QR…",
                "Connect Google Photos…",
                "Save Cookie",
                "Save Token",
                "Clear Weibo cookie…",
                "Clear Google Photos token…",
            ],
            Self::Appearance => &[
                "Colors and themes",
                "Language and text",
                "Window and motion",
                "Language",
                DEFAULT_FONT_LABEL,
                RESET_STYLE_LABEL,
                "Text size",
                "Window size",
                WINDOW_SIZE_HINT,
                "Reduce motion",
            ],
            Self::Schedule => &[
                "Live Feed Watch",
                "Scheduled Sync",
                "Scheduled Cleanup",
                WATCH_CHECK_LABEL,
                INCLUDE_ARCHIVE_LABEL,
                "Search & Trash",
                "Archive to Trash",
            ],
            Self::Library(ConfigGroup::Photos) => &[
                "Weibo metadata",
                "Faces only",
                "All photos",
                "Only one person",
                "Filter by aspect ratio",
                "Mark high-scoring photos as favorites",
            ],
            Self::Library(ConfigGroup::Search) => &[
                "Included albums",
                "Excluded albums",
                "Limit to included albums",
                "Keyword",
                "Add keyword",
                "Edit custom filters",
                "Remove unsupported collections",
            ],
            Self::Library(ConfigGroup::Duplicates) => &[
                "Duplicate detection",
                "Distance overrides by UID",
                "UIDs separated by commas",
            ],
            Self::Library(ConfigGroup::Performance) => &[
                "Worker limits",
                "Face screening device",
                "Check the feed for new posts",
            ],
            Self::Storage => &[
                "Library database",
                "Configuration file",
                "Diagnostics",
                "Copy diagnostics",
                "Storage & diagnostics",
                "Studio updates",
                "Check for updates",
                "Update & restart",
                "Download update",
            ],
        };
        let keys = commands
            .iter()
            .copied()
            .chain(
                Language::CHOICES
                    .iter()
                    .filter(|_| self == Self::Appearance)
                    .map(|&(_, label)| label),
            )
            .chain((self == Self::Appearance).then_some("Color scheme"))
            .chain((self == Self::Appearance).then_some("Light theme"))
            .chain((self == Self::Appearance).then_some("Dark theme"))
            .chain((self == Self::Appearance).then_some("Default"))
            .chain(all_variant_names().filter(|_| self == Self::Appearance));
        let mut terms = terms.to_owned();
        push_search_key(&mut terms, self.label_key());
        if let Some((category, leaf)) = legacy_navigation_keys(self) {
            // Kit filters literal substrings, not token intersections.
            for &(language, _) in Language::CHOICES {
                let label = format!(
                    "{} · {}",
                    language.translate(category),
                    language.translate(leaf)
                );
                terms.push(' ');
                terms.push_str(&label);
                terms.push(' ');
                terms.push_str(&label.replace(" · ", " "));
            }
        }
        if let Self::Library(group) = self {
            for label in crate::library::fields::labels(group) {
                push_search_key(&mut terms, label);
            }
        }
        if self == Self::Library(ConfigGroup::Search) {
            for label in w2g_core::config_profiles::COLLECTION_CHOICES {
                push_search_key(&mut terms, label);
            }
        }
        if self == Self::Schedule {
            for field in TimerField::ALL {
                push_search_key(&mut terms, field.name());
            }
        }
        for key in keys {
            push_search_key(&mut terms, key);
        }
        terms
    }

    // Only Quick Launcher ranks partial word matches. Settings filters its own items.
    fn search_score(self, query: &str) -> Option<(bool, usize, usize)> {
        let mut words = search_words(query).peekable();
        words.peek()?;
        // A complete multi-word destination title is more specific than
        // matching the same words separately in another group's controls.
        // Single words still retain the existing broad/partial-match behavior.
        let exact_title = search_words(query).nth(1).is_some()
            && Language::CHOICES.iter().any(|&(language, _)| {
                let exact =
                    |label: &str| search_words(&vietnamese_fold(label)).eq(search_words(query));
                exact(language.translate(self.label_key()))
                    || legacy_navigation_keys(self).is_some_and(|(category, leaf)| {
                        exact(&format!(
                            "{} {}",
                            language.translate(category),
                            language.translate(leaf)
                        ))
                    })
            });
        let mut titles = String::new();
        push_search_key(&mut titles, self.label_key());
        let terms = self.search_terms();
        let terms = vietnamese_fold(&terms);
        let titles = vietnamese_fold(&titles);
        let (exact_hits, title_hits) =
            words.try_fold((0, 0), |(exact_hits, title_hits), query| {
                // Keep one- and two-letter prefixes broad. Longer whole words
                // outrank partial matches; only break partial ties with titles.
                let long_word = query.chars().nth(2).is_some();
                let exact = search_words(&terms)
                    .filter(|word| word.starts_with(query))
                    .map(|word| long_word && word == query)
                    .max()?;
                let title_prefix = long_word
                    && !exact
                    && search_words(&titles).any(|word| word.starts_with(query));
                Some((
                    exact_hits + usize::from(exact),
                    title_hits + usize::from(title_prefix),
                ))
            })?;
        Some((exact_title, exact_hits, title_hits))
    }
}

// Qualified names appeared in earlier releases. Keep them searchable without
// repeating category prefixes in the sidebar, page header or launcher.
fn legacy_navigation_keys(section: Section) -> Option<(&'static str, &'static str)> {
    match section {
        Section::Library(ConfigGroup::Photos) => Some(("Photo rules", "Defaults")),
        Section::Library(ConfigGroup::Duplicates) => Some(("Photo rules", section.label_key())),
        Section::Library(ConfigGroup::Performance) | Section::Storage => {
            Some(("System", section.label_key()))
        }
        _ => None,
    }
}

fn push_search_key(terms: &mut String, key: &str) {
    terms.push(' ');
    terms.push_str(key);
    for &(language, _) in Language::CHOICES {
        let translated = language.translate(key);
        if translated != key {
            terms.push(' ');
            terms.push_str(translated);
        }
    }
}

pub fn search_sections(query: &str) -> impl Iterator<Item = Section> + use<> {
    let scores = Section::ALL.map(|section| section.search_score(query));
    let best = scores.iter().copied().flatten().max();
    Section::ALL
        .into_iter()
        .zip(scores)
        .filter_map(move |(section, score)| (score.is_some() && score == best).then_some(section))
}

fn search_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
}
