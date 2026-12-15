//! Typed Google Photos `PhotosFeService` search, predicate AST, filter, and autocomplete codecs.
//!
//! Field tags and message layouts match Google's `photos.media.client.*` and
//! `social.frontend.photos.data.*` schemas served by `PhotosSearchItems`,
//! `PhotosSearchUserItems`, and `PhotosGetSearchAutoComplete`.
//!
//! # Empirically verified server rules
//!
//! - `PhotosSearchItems` and `PhotosSearchUserItems` accept **conjunctive (`AND`)** queries only via
//!   `StructuredSearchQuery.search_predicate` (`tag 8.2.1` / `tag 1.2.1`). Neither `SearchQuery`,
//!   `StructuredSearchQuery`, `SearchPredicate` (`tags 1..=24`), nor `SearchFilter` (`tag 14` on
//!   `PhotosSearchUserItemsRequest`) defines a negation or exclusion field.
//! - Free-text negation tokens (`-term` at start of string or after whitespace, in either
//!   `SearchQuery.text` or `PhotosSearchItemsRequest.search_string`) trigger a server-side parser
//!   crash (`HTTP 500`, `[13, "Internal error encountered."]`) across both sort orders.
//! - Free-text `NOT` and `OR` are tokenized as ordinary positive terms rather than boolean operators.
//! - Double-quoted phrases (`"\"exact phrase\""`) enforce exact OCR/caption/text phrase matching.
//! - When `SearchQuery.structured_search_query` (`tag 2`) is populated, Google ignores
//!   `SearchQuery.text` (`tag 1`) as a filter and treats it as a display label only. Combine text
//!   with structured predicates by placing a [`SearchPredicateSpec::Text`] (`tag 19`) entry inside
//!   `StructuredSearchQuery.search_predicate` (at most one `TextPredicate` per query; multiple
//!   `TextPredicate` entries return `0` items on `MostRecent` and `HTTP 500` on `MostRelevant`).
//! - [`SearchPredicateSpec::Collection`] (`tag 16`) enumerates a single album standalone under
//!   [`SearchSortOrder::MostRecent`] only; combining it with other predicates returns `0` items on
//!   `MostRecent` and `HTTP 500` on `MostRelevant`. Scope searches to albums via local `state.sqlite3`
//!   dedup-key membership instead.
//! - [`SearchPredicateSpec::Entity`] (`tag 3`, Knowledge Graph MIDs such as `"/m/01n5jq"` for
//!   Posters, `"/m/0sgh53y"` for Selfies, `"/m/01zbnw"` for Screenshots) queries Google's visual
//!   classifier directly without matching Weibo post captions or album titles. Candidate MIDs come
//!   from `GET_LIBRARY_STATE` `root.10` clusters or `PhotosGetSearchAutoComplete` (0 search budget).

use prost::Message;
use serde_json::{Value, json};

use crate::error::RpcError;
use crate::proto::ProtoWriter;

/// Sort order / result class (`tag 7` on `PhotosSearchItemsRequest`, `tag 6` on `PhotosSearchUserItemsRequest`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum SearchSortOrder {
    /// Reverse-chronological order (`sort_order = 1`).
    MostRecent = 1,
    /// Relevance-ranked order including archived items (`sort_order = 2`).
    MostRelevant = 2,
}

impl SearchSortOrder {
    /// Both result classes walked to union chronological and relevance-ranked (archived-inclusive) matches.
    pub const ALL: [Self; 2] = [Self::MostRecent, Self::MostRelevant];

    /// Wire integer code sent in `PhotosSearchItemsRequest.sort_order`.
    #[must_use]
    pub const fn code(self) -> i64 {
        self as i64
    }
}

/// Ownership filter (`photos.media.client.ItemOwnership`, `tag 9` on `PhotosSearchItemsRequest`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum SearchItemOwnership {
    Unspecified = 0,
    MyItemsOnly = 1,
    SharedOnly = 2,
}

impl SearchItemOwnership {
    #[must_use]
    pub const fn code(self) -> i64 {
        self as i64
    }
}

/// Suggestion category (`photos.media.client.AutoCompleteCategory`) for `PhotosGetSearchAutoComplete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(i32)]
pub enum AutoCompleteCategory {
    #[default]
    Unspecified = 0,
    People = 1,
    Places = 2,
    Things = 3,
    Documents = 4,
    Albums = 5,
    Text = 6,
}

impl AutoCompleteCategory {
    #[must_use]
    pub const fn code(self) -> i32 {
        self as i32
    }
}

/// One query slot inside `photos.media.client.AutoCompleteItemsRequest` (`PhotosGetSearchAutoComplete`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoCompleteQuerySpec {
    pub partial_query_string: String,
    pub category: AutoCompleteCategory,
    pub items_per_page: Option<i32>,
    pub resume_token: Option<String>,
    pub include_hidden: bool,
}

impl AutoCompleteQuerySpec {
    /// Build a prefix autocomplete lookup for `partial_query_string` in `category`.
    #[must_use]
    pub fn new(partial_query_string: impl Into<String>, category: AutoCompleteCategory) -> Self {
        Self {
            partial_query_string: partial_query_string.into(),
            category,
            items_per_page: Some(10),
            resume_token: None,
            include_hidden: false,
        }
    }

    fn to_jspb(&self) -> Value {
        let cat =
            (self.category != AutoCompleteCategory::Unspecified).then_some(self.category.code());
        let inc = self.include_hidden.then_some(true);
        json!([
            self.partial_query_string,
            cat,
            self.items_per_page,
            self.resume_token,
            inc
        ])
    }
}

/// Typed predicate inside `photos.media.client.StructuredSearchQuery.search_predicate` (`tags 1..=24`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchPredicateSpec {
    /// `tag 1` (`PersonPredicate`): face/person cluster media key (`AF1Qip...`).
    Person { cluster_media_key: String },
    /// `tag 2` (`PlacePredicate`): geographic feature identifier.
    Place { feature_id: String },
    /// `tag 3` (`EntityPredicate`): Knowledge Graph MID (e.g. `"/m/01n5jq"` Posters) and optional cluster ID.
    Entity {
        entity_id: String,
        cluster_id: Option<String>,
    },
    /// `tag 4` (`DatePredicate`): calendar date (`day = 0` matches an entire month; `month = 0` matches a year).
    Date { year: i32, month: i32, day: i32 },
    /// `tag 5` (`VideosPredicate`): video items.
    Videos,
    /// `tag 6` (`MotionPhotosPredicate`): Live / Motion Photo items.
    MotionPhotos,
    /// `tag 7` (`FavoritesPredicate`): favorited items.
    Favorites,
    /// `tag 8` (`ArchivedPredicate`): archived items.
    Archived,
    /// `tag 11` (`ScannerPredicate`): scanned documents.
    Scanner,
    /// `tag 12` (`NoPeoplePredicate`): photos containing no detected people.
    NoPeople,
    /// `tag 13` (`PeopleGroupPredicate`): multi-person / group cluster predicate.
    PeopleGroup { include_cluster_id: i32 },
    /// `tag 16` (`CollectionPredicate`): album media key (`MostRecent` standalone only; cannot combine with other predicates).
    Collection { media_key: String },
    /// `tag 19` (`TextPredicate`): structured text/OCR/caption term (at most one per `StructuredSearchQuery`).
    Text { query: String },
    /// `tag 22` (`FunctionalCategoryPredicate`): utility/document cluster ID (`AF1Qip...`) or special category (`14` = Screenshots & recordings).
    FunctionalCategory {
        cluster_id: Option<String>,
        category: Option<i64>,
    },
    /// `tag 24` (`RawPredicate`): RAW camera files.
    Raw,
}

/// High-level `photos.media.client.SearchQuery` (`tag 8` on `PhotosSearchItemsRequest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchQuerySpec {
    /// Free-text / exact-quoted query (`SearchQuery.text`, `tag 1`).
    Text(String),
    /// Conjunctive (`AND`) predicate list (`SearchQuery.structured_search_query`, `tag 2`).
    Structured {
        predicates: Vec<SearchPredicateSpec>,
        label: Option<String>,
    },
}

#[derive(Clone, PartialEq, Message)]
struct StrTag1Wire {
    #[prost(string, optional, tag = "1")]
    value: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct BoolTag1Wire {
    #[prost(bool, optional, tag = "1")]
    place_holder_for_apiary: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct Int32Tag1Wire {
    #[prost(int32, optional, tag = "1")]
    value: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct ClusterRefWire {
    #[prost(message, optional, tag = "1")]
    cluster_id: Option<StrTag1Wire>,
    #[prost(string, optional, tag = "2")]
    cluster_media_key: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct PersonPredicateWire {
    #[prost(message, optional, tag = "1")]
    cluster_ref: Option<ClusterRefWire>,
}

#[derive(Clone, PartialEq, Message)]
struct EntityPredicateWire {
    #[prost(string, optional, tag = "1")]
    entity_id: Option<String>,
    #[prost(message, optional, tag = "2")]
    cluster_id: Option<StrTag1Wire>,
}

#[derive(Clone, PartialEq, Message)]
struct CalendarDateWire {
    #[prost(int32, optional, tag = "1")]
    year: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    month: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    day: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct DatePredicateWire {
    #[prost(message, optional, tag = "1")]
    date: Option<CalendarDateWire>,
}

#[derive(Clone, PartialEq, Message)]
struct CollectionPredicateWire {
    #[prost(message, optional, tag = "1")]
    collection_id: Option<StrTag1Wire>,
}

#[derive(Clone, PartialEq, Message)]
struct FunctionalCategoryPredicateWire {
    #[prost(message, optional, tag = "2")]
    functional_cluster_id: Option<StrTag1Wire>,
    #[prost(int64, optional, tag = "3")]
    functional_cluster_category: Option<i64>,
}

#[derive(Clone, PartialEq, Message)]
struct SearchPredicateWire {
    #[prost(message, optional, tag = "1")]
    person: Option<PersonPredicateWire>,
    #[prost(message, optional, tag = "2")]
    place: Option<StrTag1Wire>,
    #[prost(message, optional, tag = "3")]
    entity: Option<EntityPredicateWire>,
    #[prost(message, optional, tag = "4")]
    date: Option<DatePredicateWire>,
    #[prost(message, optional, tag = "5")]
    videos: Option<BoolTag1Wire>,
    #[prost(message, optional, tag = "6")]
    motion_photos: Option<BoolTag1Wire>,
    #[prost(message, optional, tag = "7")]
    favorites: Option<BoolTag1Wire>,
    #[prost(message, optional, tag = "8")]
    archived: Option<BoolTag1Wire>,
    #[prost(message, optional, tag = "11")]
    scanner: Option<BoolTag1Wire>,
    #[prost(message, optional, tag = "12")]
    no_people: Option<()>,
    #[prost(message, optional, tag = "13")]
    people_group: Option<Int32Tag1Wire>,
    #[prost(message, optional, tag = "16")]
    collection: Option<CollectionPredicateWire>,
    #[prost(message, optional, tag = "19")]
    text: Option<StrTag1Wire>,
    #[prost(message, optional, tag = "22")]
    functional_category: Option<FunctionalCategoryPredicateWire>,
    #[prost(message, optional, tag = "24")]
    raw: Option<BoolTag1Wire>,
}

#[derive(Clone, PartialEq, Message)]
struct StructuredSearchQueryWire {
    #[prost(message, repeated, tag = "1")]
    search_predicate: Vec<SearchPredicateWire>,
    #[prost(string, optional, tag = "2")]
    label: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct SearchQueryWire {
    #[prost(string, optional, tag = "1")]
    text: Option<String>,
    #[prost(message, optional, tag = "2")]
    structured_search_query: Option<StructuredSearchQueryWire>,
}

const fn apiary_true() -> BoolTag1Wire {
    BoolTag1Wire {
        place_holder_for_apiary: Some(true),
    }
}

fn predicate_to_wire(spec: &SearchPredicateSpec) -> SearchPredicateWire {
    let mut w = SearchPredicateWire::default();
    match spec {
        SearchPredicateSpec::Person { cluster_media_key } => {
            w.person = Some(PersonPredicateWire {
                cluster_ref: Some(ClusterRefWire {
                    cluster_id: None,
                    cluster_media_key: Some(cluster_media_key.clone()),
                }),
            });
        }
        SearchPredicateSpec::Place { feature_id } => {
            w.place = Some(StrTag1Wire {
                value: Some(feature_id.clone()),
            });
        }
        SearchPredicateSpec::Entity {
            entity_id,
            cluster_id,
        } => {
            w.entity = Some(EntityPredicateWire {
                entity_id: Some(entity_id.clone()),
                cluster_id: cluster_id.as_ref().map(|id| StrTag1Wire {
                    value: Some(id.clone()),
                }),
            });
        }
        SearchPredicateSpec::Date { year, month, day } => {
            w.date = Some(DatePredicateWire {
                date: Some(CalendarDateWire {
                    year: Some(*year),
                    month: Some(*month),
                    day: Some(*day),
                }),
            });
        }
        SearchPredicateSpec::Videos => w.videos = Some(apiary_true()),
        SearchPredicateSpec::MotionPhotos => w.motion_photos = Some(apiary_true()),
        SearchPredicateSpec::Favorites => w.favorites = Some(apiary_true()),
        SearchPredicateSpec::Archived => w.archived = Some(apiary_true()),
        SearchPredicateSpec::Scanner => w.scanner = Some(apiary_true()),
        SearchPredicateSpec::NoPeople => w.no_people = Some(()),
        SearchPredicateSpec::PeopleGroup { include_cluster_id } => {
            w.people_group = Some(Int32Tag1Wire {
                value: Some(*include_cluster_id),
            });
        }
        SearchPredicateSpec::Collection { media_key } => {
            w.collection = Some(CollectionPredicateWire {
                collection_id: Some(StrTag1Wire {
                    value: Some(media_key.clone()),
                }),
            });
        }
        SearchPredicateSpec::Text { query } => {
            w.text = Some(StrTag1Wire {
                value: Some(query.clone()),
            });
        }
        SearchPredicateSpec::FunctionalCategory {
            cluster_id,
            category,
        } => {
            w.functional_category = Some(FunctionalCategoryPredicateWire {
                functional_cluster_id: cluster_id.as_ref().map(|id| StrTag1Wire {
                    value: Some(id.clone()),
                }),
                functional_cluster_category: *category,
            });
        }
        SearchPredicateSpec::Raw => w.raw = Some(apiary_true()),
    }
    w
}

fn predicate_to_jspb(spec: &SearchPredicateSpec) -> Value {
    let set_slot = |tag: usize, val: Value| -> Value {
        let mut arr = vec![Value::Null; tag];
        arr[tag - 1] = val;
        Value::Array(arr)
    };
    match spec {
        SearchPredicateSpec::Person { cluster_media_key } => {
            set_slot(1, json!([[null, cluster_media_key]]))
        }
        SearchPredicateSpec::Place { feature_id } => set_slot(2, json!([feature_id])),
        SearchPredicateSpec::Entity {
            entity_id,
            cluster_id,
        } => set_slot(
            3,
            match cluster_id {
                Some(cid) => json!([entity_id, [cid]]),
                None => json!([entity_id]),
            },
        ),
        SearchPredicateSpec::Date { year, month, day } => set_slot(4, json!([[year, month, day]])),
        SearchPredicateSpec::Videos => set_slot(5, json!([true])),
        SearchPredicateSpec::MotionPhotos => set_slot(6, json!([true])),
        SearchPredicateSpec::Favorites => set_slot(7, json!([true])),
        SearchPredicateSpec::Archived => set_slot(8, json!([true])),
        SearchPredicateSpec::Scanner => set_slot(11, json!([true])),
        SearchPredicateSpec::NoPeople => set_slot(12, json!([])),
        SearchPredicateSpec::PeopleGroup { include_cluster_id } => {
            set_slot(13, json!([include_cluster_id]))
        }
        SearchPredicateSpec::Collection { media_key } => set_slot(16, json!([[media_key]])),
        SearchPredicateSpec::Text { query } => set_slot(19, json!([query])),
        SearchPredicateSpec::FunctionalCategory {
            cluster_id,
            category,
        } => set_slot(
            22,
            json!([null, cluster_id.as_ref().map(|cid| json!([cid])), category]),
        ),
        SearchPredicateSpec::Raw => set_slot(24, json!([true])),
    }
}

/// Encode a [`SearchQuerySpec`] into `photos.media.client.SearchQuery` binary Protobuf bytes (`tag 8` payload).
#[must_use]
pub fn encode_search_query_proto(query: &SearchQuerySpec) -> Vec<u8> {
    let wire = match query {
        SearchQuerySpec::Text(text) => SearchQueryWire {
            text: Some(text.clone()),
            structured_search_query: None,
        },
        SearchQuerySpec::Structured { predicates, label } => SearchQueryWire {
            text: None,
            structured_search_query: Some(StructuredSearchQueryWire {
                search_predicate: predicates.iter().map(predicate_to_wire).collect(),
                label: label.clone(),
            }),
        },
    };
    wire.encode_to_vec()
}

/// Encode a [`SearchQuerySpec`] into JSPB `SearchQuery` array representation (`args[7]`).
#[must_use]
pub fn encode_search_query_jspb(query: &SearchQuerySpec) -> Value {
    match query {
        SearchQuerySpec::Text(text) => json!([text]),
        SearchQuerySpec::Structured { predicates, label } => {
            let preds: Vec<Value> = predicates.iter().map(predicate_to_jspb).collect();
            match label {
                Some(lbl) => json!([null, [preds, lbl]]),
                None => json!([null, [preds]]),
            }
        }
    }
}

/// Encode a full JSPB `PhotosSearchItemsRequest` payload.
#[must_use]
pub fn encode_search_items_jspb_request(
    query: &SearchQuerySpec,
    sort_order: SearchSortOrder,
    items_per_page: i32,
    resume_token: Option<&str>,
) -> Value {
    json!([
        null,
        null,
        resume_token,
        null,
        items_per_page,
        null,
        sort_order.code(),
        encode_search_query_jspb(query),
        null,
        [1, 1]
    ])
}

/// Encode a binary-Protobuf `PhotosSearchItemsRequest` preserving Google's `[8, 3]` wire order when `items_per_page` and `sort_order` are omitted.
pub fn encode_search_items_proto_request(
    query: &SearchQuerySpec,
    sort_order: Option<SearchSortOrder>,
    items_per_page: Option<i32>,
    resume_token: Option<&str>,
) -> Result<Vec<u8>, RpcError> {
    let query_bytes = encode_search_query_proto(query);
    if query_bytes.is_empty() {
        return Err(RpcError::Other(
            "PhotosSearchItems SearchQuery payload cannot be empty".to_owned(),
        ));
    }
    let mut w = ProtoWriter::with_capacity(query_bytes.len() + 32);
    if let Some(limit) = items_per_page {
        w.write_int(5, i64::from(limit))?;
    }
    if let Some(order) = sort_order {
        w.write_int(7, order.code())?;
    }
    w.write_bytes(8, &query_bytes)?;
    if let Some(tok) = resume_token.filter(|s| !s.is_empty()) {
        w.write_str(3, tok)?;
    }
    Ok(w.into_bytes())
}

/// Encode a JSPB `PhotosGetSearchAutoComplete` request (`photos.media.client.AutoCompleteItemsRequest`).
#[must_use]
pub fn encode_search_autocomplete_jspb_request(queries: &[AutoCompleteQuerySpec]) -> Value {
    let items: Vec<Value> = queries.iter().map(AutoCompleteQuerySpec::to_jspb).collect();
    json!([[items]])
}
