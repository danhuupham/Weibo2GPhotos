use std::collections::BTreeMap;

use w2g_db::queries::{
    DEFAULT_PER_PAGE, MAX_PER_PAGE, PhotoFilterParams, PhotoItem, PhotoSortOrder,
};
use w2g_sync::maint::photo_actions::PhotoActionKind;

pub(super) type PhotoKey = (String, String);

pub(super) fn photo_key(photo: &PhotoItem) -> PhotoKey {
    (photo.uid.clone(), photo.pid.clone())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Filters {
    pub(super) album: String,
    pub(super) uid: String,
    pub(super) status: String,
    pub(super) note: String,
    pub(super) order: PhotoSortOrder,
    pub(super) page: i64,
    pub(super) per_page: i64,
    pub(super) resize_anchor: i64,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            album: String::new(),
            uid: String::new(),
            status: String::new(),
            note: String::new(),
            order: PhotoSortOrder::Newest,
            page: 1,
            per_page: DEFAULT_PER_PAGE,
            resize_anchor: 0,
        }
    }
}

impl Filters {
    pub(super) fn query(&self) -> PhotoFilterParams<'_> {
        let some = |s: &str| !s.is_empty();
        PhotoFilterParams {
            album: some(&self.album).then_some(self.album.as_str()),
            uid: some(&self.uid).then_some(self.uid.as_str()),
            status: some(&self.status).then_some(self.status.as_str()),
            q: some(self.note.trim()).then_some(self.note.trim()),
            order: self.order,
            page: self.page,
            per_page: self.per_page,
        }
    }

    pub(super) fn resize_page(&mut self, size: i64) -> bool {
        let size = size.clamp(1, MAX_PER_PAGE);
        if size == self.per_page {
            return false;
        }
        if self.resize_anchor / self.per_page + 1 != self.page {
            self.resize_anchor = (self.page - 1).saturating_mul(self.per_page);
        }
        self.page = self.resize_anchor / size + 1;
        self.per_page = size;
        true
    }
}

#[derive(Default)]
pub(super) struct Selection {
    pub(super) selected: BTreeMap<PhotoKey, String>,
    anchor: Option<PhotoKey>,
}

impl Selection {
    pub(super) fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    pub(super) fn toggle(&mut self, photo: &PhotoItem) {
        let key = photo_key(photo);
        if self.selected.remove(&key).is_some() {
            if self.anchor.as_ref() == Some(&key) {
                self.anchor = None;
            }
        } else {
            self.anchor = Some(key.clone());
            self.selected.insert(key, photo.status.clone());
        }
    }

    pub(super) fn range(&mut self, photos: &[PhotoItem], target: &PhotoKey) {
        let position =
            |key: &PhotoKey| photos.iter().position(|p| p.uid == key.0 && p.pid == key.1);
        let Some(end) = position(target) else { return };
        let start = self.anchor.as_ref().and_then(position).unwrap_or(end);
        for photo in &photos[start.min(end)..=start.max(end)] {
            self.selected.insert(photo_key(photo), photo.status.clone());
        }
        self.anchor = Some(target.clone());
    }

    pub(super) fn page_counts(&self, photos: &[PhotoItem]) -> (usize, usize) {
        let mut selected = 0;
        let mut uploaded = 0;
        for photo in photos {
            if self.selected.contains_key(&photo_key(photo)) {
                selected += 1;
                uploaded += usize::from(photo.status == "uploaded");
            }
        }
        (selected, uploaded)
    }

    pub(super) fn toggle_page(&mut self, photos: &[PhotoItem]) {
        if !photos.is_empty() && self.page_counts(photos).0 == photos.len() {
            for photo in photos {
                self.selected.remove(&photo_key(photo));
            }
            if self.selected.is_empty() {
                self.anchor = None;
            }
        } else {
            for photo in photos {
                self.selected.insert(photo_key(photo), photo.status.clone());
            }
            self.anchor = photos.last().map(photo_key);
        }
    }

    pub(super) fn update_statuses(&mut self, photos: &[PhotoItem]) {
        for photo in photos {
            if let Some(status) = self.selected.get_mut(&photo_key(photo)) {
                status.clone_from(&photo.status);
            }
        }
    }

    pub(super) fn targets(&self, kind: PhotoActionKind) -> impl Iterator<Item = &PhotoKey> {
        let status = match kind {
            PhotoActionKind::Restore => "trashed",
            PhotoActionKind::Trash | PhotoActionKind::Archive | PhotoActionKind::Unarchive => {
                "uploaded"
            }
        };
        self.selected
            .iter()
            .filter(move |(_, value)| *value == status)
            .map(|(key, _)| key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_keeps_anchor_in_new_visible_range() {
        let mut filters = Filters {
            page: 7,
            per_page: 18,
            ..Filters::default()
        };
        assert!(filters.resize_page(25));
        assert_eq!((filters.page, filters.per_page), (5, 25));
    }

    #[test]
    fn action_targets_are_immutable_and_only_contain_eligible_uids() {
        let selected = BTreeMap::from([
            (("uid_a".into(), "shared_pid".into()), "uploaded".into()),
            (("uid_b".into(), "shared_pid".into()), "trashed".into()),
            (("uid_c".into(), "pending_pid".into()), "pending".into()),
        ]);
        let mut selection = Selection {
            selected,
            anchor: None,
        };
        let trash: Vec<_> = selection.targets(PhotoActionKind::Trash).cloned().collect();
        assert_eq!(
            selection
                .targets(PhotoActionKind::Restore)
                .cloned()
                .collect::<Vec<_>>(),
            [("uid_b".into(), "shared_pid".into())]
        );
        selection.clear();
        assert_eq!(trash, [("uid_a".into(), "shared_pid".into())]);
    }
}
