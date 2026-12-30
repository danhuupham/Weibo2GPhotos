# Google Photos RPC endpoints and rate limits

[Documentation](../README.md#reference) ·
[Authentication](#authentication-and-request-headers) ·
[Endpoints](#endpoint-catalog) · [Quotas](#quota-buckets-and-rate-limits) ·
[Pacing](#where-limits-and-pacing-are-set) ·
[Search](#search-query-schema-and-server-behavior)

[`w2g-gphotos`](../../crates/w2g-gphotos/src/lib.rs) uses `GP_AUTH_DATA` for
Google Photos requests. Check
[`endpoints.rs`](../../crates/w2g-gphotos/src/rpc/transport/endpoints.rs) for
exact endpoint URLs, [`protocol.rs`](../../crates/w2g-gphotos/src/rpc/protocol.rs)
for wire formats and
[`search_proto.rs`](../../crates/w2g-gphotos/src/rpc/search_proto.rs) for search
messages.

## Authentication and request headers

1. Optional unofficial Embedded Setup onboarding
   ([`embedded_auth.rs`](../../crates/w2g-gphotos/src/embedded_auth.rs))
   exchanges a user-supplied `oauth_token` cookie from
   `https://accounts.google.com/EmbeddedSetup` at
   `https://android.clients.google.com/auth` (strictly rejecting redirects; not
   a registered Google OAuth grant) for an account email and Android master
   token, constructs canonical 11-field `GP_AUTH_DATA`, and verifies live
   access with `bearer_token` + `find_remote_media_by_hash` before saving.
2. `RpcApi::fetch_auth_token` exchanges `GP_AUTH_DATA` (`REQUIRED_AUTH_KEYS`) at
   `https://android.googleapis.com/auth`. It sends
   `application/x-www-form-urlencoded` with
   `app=com.google.android.apps.photos`.
3. `RpcApi::bearer_token` caches the short-lived `Bearer` token in `AuthCache`
   with a `TOKEN_EXPIRY_BUFFER` safety margin.
4. An HTTP 401 invalidates the cached token and triggers one retry with a fresh
   token.

> [!IMPORTANT]
> `COMMIT_UPLOAD` is the exception. `post_proto_commit` never replays a commit
> on HTTP 401 because a second commit could create duplicates.

### Transport and headers

[`ReqwestRpcTransport`](../../crates/w2g-gphotos/src/rpc/transport/http.rs)
keeps separate RPC and upload pools and scales the PUT
timeout to the payload size.

- **Bearer `User-Agent`** —
  `com.google.android.apps.photos/49029607 (Linux; U; Android 9; en_US; Pixel XL; Build/PQ2A.190205.001; Cronet/127.0.6510.5) (gzip)`
- **Token exchange `User-Agent`** —
  `GoogleAuth/1.4 (Pixel XL PQ2A.190205.001); gzip`
- **Extension headers** — `ext_headers = true` adds `x-goog-ext-173412678-bin`
  and `x-goog-ext-174067345-bin`. `FIND_REMOTE_MEDIA`, `MOVE_TO_TRASH`
  (including restore) and `SET_ARCHIVED_URL` omit them.

## Endpoint catalog

[Authentication and upload](#authentication-and-upload) ·
[Albums](#upload-and-album-membership) ·
[Metadata](#metadata-and-library-changes) · [Search](#search-and-library-lists)
· [Collections](#collections-and-covers)

Look up an endpoint by its constant in
[`endpoints.rs`](../../crates/w2g-gphotos/src/rpc/transport/endpoints.rs).
Each entry lists the caller, payload and retry policy. The `ext` marker indicates
[extension headers](#transport-and-headers).

### Authentication and upload

- **`EMBEDDED_SETUP_AUTH_URL`** · `POST https://android.clients.google.com/auth`
  - **Caller.** `connect_embedded_setup`
    ([`embedded_auth.rs`](../../crates/w2g-gphotos/src/embedded_auth.rs)).
  - **Wire format.** Form-urlencoded (`ac2dm` master-token exchange).
  - **Batch and retry.** `1` request, `0` retries, strict no-redirect policy.
- **`AUTH_TOKEN_URL`** · `POST https://android.googleapis.com/auth`
  - **Caller.** `RpcApi::fetch_auth_token`
    ([`auth_cache.rs`](../../crates/w2g-gphotos/src/rpc/transport/auth_cache.rs)).
  - **Wire format.** Form-urlencoded.
  - **Batch and retry.** `RETRIES = 2`.
- **`SCOTTY_UPLOAD_URL`** ·
  `PUT https://photos.googleapis.com/data/upload/uploadmedia/interactive`
  - **Caller.** Stage 1 upload
    ([`upload.rs`](../../crates/w2g-gphotos/src/rpc/client/upload.rs)).
  - **Wire format.** Raw bytes → Protobuf `ScottyTicket`.
  - **Batch and retry.** `1` item, `0` HTTP retries, `[runtime].upload_ceiling`.

### Numeric RPCs

For numeric paths, `...` stands for `https://photosdata-pa.googleapis.com`.

#### Upload and album membership

- **`COMMIT_UPLOAD_URL`** · `POST .../6439526531001121323/16538846908252377752`
  - **Caller.** Stage 2 commit + field `20` caption
    ([`upload.rs`](../../crates/w2g-gphotos/src/rpc/client/upload.rs)).
  - **Wire format.** Protobuf (`ext`).
  - **Batch and retry.** Up to `50` (`COMMIT_BATCH_SIZE`), `0` transport
    retries, `PriorityGate` priority.
- **`CREATE_ALBUM_URL`** · `POST .../6439526531001121323/8386163679468898444`
  - **Caller.**
    [`album bind --create`](../../crates/weibo2gphotos/src/cli/album_binding.rs)
    and [creation with photos](../../crates/w2g-gphotos/src/rpc/client/albums.rs).
  - **Wire format.** Protobuf (`ext`). An empty album sends only the title
    (field 1) and mode `2` (field 3). Mode `1` includes an initial batch of
    media keys (field 4).
  - **Batch and retry.** Up to `500` (`ALBUM_BATCH_SIZE`), `0` HTTP retries,
    `PriorityGate` priority.
- **`ADD_MEDIA_TO_ALBUM_URL`** ·
  `POST .../6439526531001121323/484917746253879292`
  - **Caller.** Album append
    ([`albums.rs`](../../crates/w2g-gphotos/src/rpc/client/albums.rs)).
  - **Wire format.** Protobuf (`ext`).
  - **Batch and retry.** Up to `500` (`ALBUM_BATCH_SIZE`), `PriorityGate`
    priority.
- **`RENAME_ALBUM_URL`** · `POST .../6439526531001121323/16466587394238175348`
  - **Caller.** `Client::rename_album`, album title reconciliation
    ([`endpoints.rs`](../../crates/w2g-gphotos/src/rpc/transport/endpoints.rs),
    [`collections.rs`](../../crates/w2g-gphotos/src/collections.rs)).
  - **Wire format.** Protobuf (`ext`), fields `1`=album key, `2`=new title,
    `3`=`1`.
  - **Batch and retry.** `1` album, `PriorityGate` priority, idempotent.
- **`GET_LIBRARY_STATE_URL`** ·
  `POST .../6439526531001121323/18047484249733410717`
  - **Caller.** [`list_albums`](../../crates/w2g-gphotos/src/rpc/client/albums.rs)
    and [`list_library_dedup_keys`](../../crates/w2g-gphotos/src/rpc/client/session.rs).
  - **Wire format.** Protobuf (`ext`).
  - **Batch and retry.** Paginated, `RETRIES = 2`.
- **`FIND_REMOTE_MEDIA_URL`** ·
  `POST .../6439526531001121323/5084965799730810217`
  - **Caller.** [Upload recovery](../design/uploading-and-albums.md#upload-failures),
    album shard repair and credential validation. Fresh uploads skip this lookup.
  - **Wire format.** Protobuf (no `ext`).
  - **Batch and retry.** `1` SHA-1, `RETRIES = 2`.

#### Metadata and library changes

- **`SET_CAPTION_URL`** · `POST .../6439526531001121323/1552790390512470739`
  - **Caller.** Fallback captions
    ([`captions.rs`](../../crates/w2g-gphotos/src/metadata/captions.rs)).
  - **Wire format.** Protobuf (`ext`).
  - **Batch and retry.** `1` item (`CAPTION_WORKERS = 6`), `PriorityGate`
    background.
- **`SET_FAVORITE_URL`** · `POST .../6439526531001121323/5144645502632292153`
  - **Caller.** Favorites
    ([`favorites.rs`](../../crates/w2g-gphotos/src/metadata/favorites.rs)).
  - **Wire format.** Protobuf (`ext`).
  - **Batch and retry.** Up to `500` (chunked by `FAVORITE_BATCH_SIZE`,
    re-chunked by `ALBUM_BATCH_SIZE` in `Client::set_favorites`), `PriorityGate`
    background. Single and batched favorites use
    [`RETRY_MUTATION`](../../crates/w2g-core/src/pacing.rs). Offline tests can
    disable backoff sleeps with
    [`Client::with_retry_sleeps(false)`](../../crates/w2g-gphotos/src/rpc/client/session.rs)
    while exercising the same retry policy.
- **`MOVE_TO_TRASH_URL`** · `POST .../6439526531001121323/17490284929287180316`
  - **Caller.** Displaced/search trash and `restore-trash`
    ([`trash.rs`](../../crates/w2g-gphotos/src/trash.rs)).
  - **Wire format.** Protobuf (no `ext`).
  - **Batch and retry.** `50` (`TRASH_BATCH_SIZE` / `RESTORE_BATCH_SIZE`),
    action `1` trash (`PriorityGate` background) / action `3` restore.
- **`SET_ARCHIVED_URL`** · `POST .../6439526531001121323/6715446385130606868`
  - **Caller.** `search-and-archive`
    ([`archive.rs`](../../crates/w2g-gphotos/src/archive.rs)).
  - **Wire format.** Protobuf (no `ext`).
  - **Batch and retry.** `50` (`ARCHIVE_BATCH_SIZE`), `PriorityGate` priority.

### Frontend RPCs

The service base is
`https://photosdata-pa.googleapis.com/$rpc/social.frontend.photos.data.v1.PhotosFeService/`.
The first entry shows the full service path. The remaining paths abbreviate it
to `.../PhotosFeService/`.

#### Search and library lists

- **`PHOTOS_FE_SEARCH_ITEMS_URL`** ·
  `POST .../$rpc/social.frontend.photos.data.v1.PhotosFeService/PhotosSearchItems`
  - **Caller.** `search-and-trash`, `search-and-archive`
    ([`walker.rs`](../../crates/w2g-gphotos/src/search/walker.rs),
    [`search_proto.rs`](../../crates/w2g-gphotos/src/rpc/search_proto.rs)).
  - **Wire format.** JSPB (`ext`, `keywords`, `sort_order = 1` most recent / `2`
    most relevant) and Protobuf (`ext`, `field 8` `SearchQuery`).
  - **Batch and retry.** `0` transport retries, `RETRY_SEARCH` + `RpcBudget`.
- **`PHOTOS_FE_SEARCH_USER_ITEMS_URL`** ·
  `POST .../PhotosFeService/PhotosSearchUserItems`
  - **Caller.** Codec constants only in
    [`search_proto.rs`](../../crates/w2g-gphotos/src/rpc/search_proto.rs); no
    transport method calls this endpoint.
  - **Wire format.** JSPB or Protobuf (`ext`, `SearchFilter` facets on
    `field 14`).
  - **Batch and retry.** Not wired up.
- **`PHOTOS_FE_GET_SEARCH_AUTOCOMPLETE_URL`** ·
  `POST .../PhotosFeService/PhotosGetSearchAutoComplete`
  - **Caller.** Entity MID and cluster autocomplete encoder in
    [`search_proto.rs`](../../crates/w2g-gphotos/src/rpc/search_proto.rs),
    re-exported by [`search.rs`](../../crates/w2g-gphotos/src/search.rs); no
    transport method calls this endpoint.
  - **Wire format.** JSPB (`ext`, `AutoCompleteItemsRequest` on `field 1`).
  - **Batch and retry.** Not wired up (encoder only).
- **`PHOTOS_FE_GET_USER_ITEMS_URL`** ·
  `POST .../PhotosFeService/PhotosGetUserItems`
  - **Caller.** `archive-to-trash`
    ([`archive.rs`](../../crates/w2g-gphotos/src/archive.rs)).
  - **Wire format.** JSPB (`ext`, `sourceCode = 2`).
  - **Batch and retry.** `500`/page (`ARCHIVE_PAGE_SIZE`, max `500` pages).
- **`PHOTOS_FE_GET_USER_TRASH_URL`** ·
  `POST .../PhotosFeService/PhotosGetUserTrash`
  - **Caller.** `restore-trash`
    ([`trash.rs`](../../crates/w2g-gphotos/src/trash.rs)).
  - **Wire format.** JSPB (`ext`).
  - **Batch and retry.** Paginated (max `2000` pages).

#### Collections and covers

- **`PHOTOS_FE_GET_COLLECTION_URL`** ·
  `POST .../PhotosFeService/PhotosGetCollection`
  - **Caller.** Cover lookup and confirmation use
    [`collections.rs`](../../crates/w2g-gphotos/src/collections.rs).
    [Shard repair](../design/uploading-and-albums.md#year-sharded-overflow-albums)
    uses `read_album_page_for_repair` to reject malformed listings before using
    them for membership or counts.
  - **Wire format.** JSPB (`ext`).
  - **Batch and retry.** Paginated. The cover-lookup caller caps at `200` pages
    (`collections::DEFAULT_MAX_PAGES`); split relists are token-bounded only.
    Live use has shown 300 items per page with no request override (undated
    observation; the server may change the page size; 4 workers for covers).
- **`PHOTOS_FE_SET_COLLECTION_COVER_URL`** ·
  `POST .../PhotosFeService/PhotosSetCollectionCover`
  - **Caller.** `set-covers`
    ([`collections.rs`](../../crates/w2g-gphotos/src/collections.rs)).
  - **Wire format.** JSPB (`ext`).
  - **Batch and retry.** `1` album (`RETRY_COVER`), up to 4 concurrent in
    `set-covers`.
- **`PHOTOS_FE_REORDER_COLLECTION_URL`** ·
  `POST .../PhotosFeService/PhotosReorderCollection`
  - **Caller.** `set-sort-order`
    ([`collections.rs`](../../crates/w2g-gphotos/src/collections.rs)).
  - **Wire format.** JSPB (`ext`).
  - **Batch and retry.** `1` album (`RETRY_MUTATION`).
- **`PHOTOS_FE_REMOVE_COLLECTIONS_URL`** ·
  `POST .../PhotosFeService/PhotosRemoveCollections`
  - **Caller.** `Client::remove_collections`, `album split`
    ([`endpoints.rs`](../../crates/w2g-gphotos/src/rpc/transport/endpoints.rs),
    [`album_split.rs`](../../crates/w2g-sync/src/maint/album_split.rs)).
  - **Wire format.** JSPB (`ext`).
  - **Batch and retry.** Album ID list.
- **`PHOTOS_FE_REMOVE_ITEMS_URL`** ·
  `POST .../PhotosFeService/PhotosRemoveItems`
  - **Caller.** `Client::remove_items_from_album`
    ([`endpoints.rs`](../../crates/w2g-gphotos/src/rpc/transport/endpoints.rs)).
  - **Wire format.** JSPB (`ext`), payload `[[album_item_keys]]` (`arr[0]` of
    `PhotosGetCollection` rows, distinct from library media keys).
  - **Batch and retry.** Album-item keys; photos survive in the library.

## Quota buckets and rate limits

- Every endpoint authenticates under one Google account (`GP_AUTH_DATA`), while
  Google's frontend enforces separate rate-limit buckets by RPC method.
- `PhotosSearchItems` shares a single server quota bucket across JSPB keyword
  queries (`application/json+protobuf`) and binary Protobuf utility
  collection queries (`application/x-protobuf`).
- Exhausting `PhotosSearchItems` returns `HTTP 429` with gRPC code `8`
  (`RESOURCE_EXHAUSTED`, `"Resource has been exhausted (e.g. check quota)."`)
  and no `Retry-After` header.
- `PhotosSearchItems` enforces a short-term burst limit of roughly `20` to `30`
  calls per minute. Back-to-back calls hit `HTTP 429` after `15` to `32`
  requests and recover after about `30` seconds.
- `PhotosSearchItems` also enforces a hard rolling ceiling of `60` successful
  calls per `45` minutes (`2700` seconds). Exceeding that ceiling blocks further
  `PhotosSearchItems` calls across minute boundaries until older calls age out
  of the window.
- Other `PhotosFeService` endpoints (`PhotosGetUserItems`, `PhotosGetUserTrash`,
  `PhotosGetCollection`, `PhotosSetCollectionCover`, `PhotosReorderCollection`),
  numeric `6439526531001121323/*` RPCs, and Scotty uploads use independent
  server quota buckets. They continue returning `HTTP 200` while
  `PhotosSearchItems` is rate-limited, so `sync` and non-search maintenance run
  concurrently without sharing search quota.
- Concurrent mutations on the same library can return `HTTP 409` from per-user
  backend lock contention.
  [`PriorityGate`](../../crates/w2g-gphotos/src/rpc/gate.rs) coordinates
  priority commit and album calls against background caption, favorite, and
  trash calls (not restore-from-trash, which enters no gate) inside one `RpcApi`
  instance
  ([Direct uploads and session pooling](../design/uploading-and-albums.md#direct-uploads-and-session-pooling)).

## Where limits and pacing are set

| Constant / Policy | Default | Defined in | Effect |
| :--- | :--- | :--- | :--- |
| `SEARCH_RPC_LIMIT` | `55` | [`search.rs`](../../crates/w2g-gphotos/src/search.rs) | Rolling-window cap in `.search_rpc_budget.json` under Google's `60`-call ceiling. |
| `SEARCH_RPC_WINDOW_SEC` | `2700` | [`search.rs`](../../crates/w2g-gphotos/src/search.rs) | Rolling search RPC quota window length in seconds (`45` minutes). |
| `COLLECTION_PAGE_LIMIT` | `5` | [`search.rs`](../../crates/w2g-gphotos/src/search.rs) | Total pages per utility collection, including empty ones. Cleanup stops earlier at the first nonempty page or the end of results. |
| `SEARCH_KEYWORD_GAP_SEC` | `5.0` | [`search.rs`](../../crates/w2g-gphotos/src/search.rs) | Delay in seconds between consecutive keyword searches. |
| `SEARCH_PAGE_GAP_SEC` | `2.0` | [`search.rs`](../../crates/w2g-gphotos/src/search.rs) | Delay in seconds before continuation pages within a keyword or collection walk. |
| `DEEPEN_MAX_EXTRA_PAGES` | `10` | [`search.rs`](../../crates/w2g-gphotos/src/search.rs) | Extra continuation pages per keyword result class fetched with leftover budget after guaranteed caps; keyword-only (collections keep `DEFAULT_COLLECTION_MAX_PAGES`). |
| `RETRY_SEARCH` | See [`operations.md`](../design/operations.md#pacing-and-session-verification) | [`pacing.rs`](../../crates/w2g-core/src/pacing.rs) | Backoff policy for short-term `HTTP 429` throttling on `PhotosSearchItems`. |
| `RETRIES` | `2` | [`transport.rs`](../../crates/w2g-gphotos/src/rpc/transport.rs) | Transport retry count on `[409, 429, 500, 502, 503, 504]` (skipped on `PUT`, `CREATE_ALBUM_URL`, `COMMIT_UPLOAD_URL`, and `PhotosSearchItems`). |
| `RETRY_AFTER_MAX_SECS` | `2.0` | [`transport.rs`](../../crates/w2g-gphotos/src/rpc/transport.rs) | Maximum `Retry-After` sleep honored inside `RpcApi::send_with_retry`. |
| `COMMIT_BATCH_SIZE` | `50` | [`client.rs`](../../crates/w2g-gphotos/src/rpc/client.rs) | Maximum items committed per `COMMIT_UPLOAD` RPC. |
| `ALBUM_BATCH_SIZE` | `500` | [`client.rs`](../../crates/w2g-gphotos/src/rpc/client.rs) | Maximum keys per `ADD_MEDIA_TO_ALBUM` or `SET_FAVORITE` RPC. |
| `ALBUM_ITEM_LIMIT` | `20_000` | [`client.rs`](../../crates/w2g-gphotos/src/rpc/client.rs) | Per-album item threshold before `add_to_album` creates an overflow album. |
| `PRIORITY_DRAIN_WAIT_SECS` | `4.0` | [`gate.rs`](../../crates/w2g-gphotos/src/rpc/gate.rs) | Maximum wait for active background metadata RPCs before a priority commit starts. |
| `PRIORITY_MUTATION_WAIT_SECS` | `65.0` | [`gate.rs`](../../crates/w2g-gphotos/src/rpc/gate.rs) | Maximum wait for active priority commits before a background metadata RPC proceeds. |

## Search query schema and server behavior

[`search_proto.rs`](../../crates/w2g-gphotos/src/rpc/search_proto.rs) encodes
both binary Protobuf (`application/x-protobuf`) and positional JSPB
(`application/json+protobuf`, where 0-based array index `i` maps to Protobuf
field `i + 1`) search payloads. The field tables below summarize the client-used
subsets defined in that file; the source is authoritative for exact field
numbers and wire types. Exception: the `PhotosSearchUserItemsRequest` row is a
reference envelope only — no encoder for it exists in `search_proto.rs`.

### Request envelopes

| Message | Field | Name and wire type | Role |
| :--- | :--- | :--- | :--- |
| `PhotosSearchItemsRequest` | `1` | `search_string` (`string`) | Top-level display query string |
| `PhotosSearchItemsRequest` | `2` | `search_chip` (`repeated PhotosSearchChip`: `1` `chip_type`, `2` `chip_id`, `3` `chip_start`, `4` `chip_length`) | UI chip annotations |
| `PhotosSearchItemsRequest` | `3` | `resume_token` (`string`) | Continuation token from response slot `0` / field `1` |
| `PhotosSearchItemsRequest` | `4` | `jump_to_time_ms` (`int64`) | Timestamp seek anchor |
| `PhotosSearchItemsRequest` | `5` | `items_per_page` (`int32`) | Page size (`0` uses server default of `100`) |
| `PhotosSearchItemsRequest` | `6` | `view_type` (`ViewType` enum) | Grid layout hint |
| `PhotosSearchItemsRequest` | `7` | `sort_order` (`SortOrder`: `1` `MostRecent`, `2` `MostRelevant`) | Result ordering and recall class |
| `PhotosSearchItemsRequest` | `8` | `search_query` (`photos.media.client.SearchQuery`) | Free-text (`1` `text`) or structured (`2` `structured_search_query`) query |
| `PhotosSearchItemsRequest` | `9` | `item_ownership` (`ItemOwnership`: `1` `MyLibraryOnly`, `2` `SharedOnly`, `3` `AllVisible`) | Ownership scope |
| `PhotosSearchItemsRequest` | `10` | `experimental_flags` (`1` `enable_unified_retrieval`, `2` `enable_labelfree_i18n`) | Server retrieval flags |
| `PhotosSearchUserItemsRequest` | `1..15` | `1` `search_query`, `2` `item_mask`, `3` `suggested_query_mask`, `4` `items_per_page`, `5` `resume_token`, `6` `sort_order`, `7` `known_sort_orders`, `9` `item_ownership`, `10` `query_id`, `11` `collection_mask`, `12` `collections_to_return`, `13` `actor_mask`, `14` `search_filters` (`1` `video`, `2` `text`, `3` `favorites`, `4` `screenshots`), `15` `is_from_spell_correction_search_tip` | Faceted search endpoint envelope (reference only — no encoder in `search_proto.rs`) |
| `PhotosGetSearchAutoCompleteRequest` | `1` | `request` (`AutoCompleteItemsRequest`: `1` `repeated query` {`1` `partial_query_string`, `2` `category`, `3` `items_per_page`, `4` `resume_token`, `5` `include_hidden`}, `2` `app_page_suggestion_mask`, `3` `things_cluster_options`, `4` `client_capabilities`) | Resolves free text to Knowledge Graph MIDs and cluster media keys |

### Structured search predicates

`SearchQuery.structured_search_query` (`field 8.2`) wraps
`repeated SearchPredicate` on `field 1` and an optional `label` on `field 2`.
`photos.media.client.SearchPredicate` defines tags `1..=24`; the table below
lists the tags this client uses.

| Tag | Predicate field | Nested fields and role |
| :--- | :--- | :--- |
| `1` | `person_predicate` | `ClusterRef` (`1` `cluster_id`, `2` `cluster_media_key`) for face clusters |
| `2` | `place_predicate` | `1` `feature_id` for geographic locations |
| `3` | `entity_predicate` | `1` `entity_id` (Knowledge Graph MID such as `"/m/01n5jq"`), `2` `cluster_id` |
| `4` | `date_predicate` | `1` `date` (`1` `year`, `2` `month`, `3` `day`) |
| `5` | `videos_predicate` | `BoolTag1Wire` placeholder `true` (`[true]` in JSPB) matching video items |
| `6` | `motion_photos_predicate` | `BoolTag1Wire` placeholder `true` (`[true]` in JSPB) matching Motion Photos |
| `7` | `favorites_predicate` | `BoolTag1Wire` placeholder `true` (`[true]` in JSPB) matching starred items |
| `8` | `archived_predicate` | `BoolTag1Wire` placeholder `true` (`[true]` in JSPB) matching archived items |
| `11` | `scanner_predicate` | PhotoScan items filter |
| `12` | `no_people_predicate` | Empty message matching items without detected faces |
| `13` | `people_group_predicate` | `1` `include_cluster_id` (`int32`, singular) for co-occurring face groups |
| `16` | `collection_predicate` | `1` `collection_id` (single media-key string) |
| `19` | `text_predicate` | `1` `query` (`string`) matching OCR text, filenames, captions, and visual labels |
| `22` | `functional_category_predicate` | `2` `functional_cluster_id`, `3` `functional_cluster_category` (`1..=14`, used by utility collections) |
| `24` | `raw_predicate` | `BoolTag1Wire` placeholder `true` (`[true]` in JSPB) matching RAW camera files |

### Server query rules

- Google Photos exposes no negation field in `SearchQuery`,
  `StructuredSearchQuery`, `SearchPredicate`, or `SearchFilter`.
- Unquoted `-term` tokens in `SearchQuery.text` (`8.1`) or `search_string` (`1`)
  crash Google's parser with `HTTP 500` (`INTERNAL`, code `13`). Quoted
  `"-term"` literals avoid that crash, and
  [`cleanup.rs`](../../crates/w2g-core/src/config_profiles/cleanup.rs) rejects
  unquoted `-term` keywords at load time.
- Uppercase `NOT` and `OR` are tokenized as ordinary positive search words
  rather than boolean operators.
- Double quotes (`"exact phrase"`) enforce exact phrase matching across OCR
  text, filenames, and captions. Unquoted multi-word queries match items
  containing every token in any order.
- `StructuredSearchQuery` (`8.2`) evaluates its `search_predicate` list as a
  server-side boolean `AND`. Setting `8.2` overrides `SearchQuery.text` (`8.1`),
  leaving `8.1` as a display label only.
- A `StructuredSearchQuery` accepts at most one `text_predicate` (`19`). Sending
  two or more `text_predicate` entries returns zero items on `sort_order = 1`
  and `HTTP 500` on `sort_order = 2`.
- `collection_predicate` (`16`) works only as a standalone predicate on
  `sort_order = 1` (`MostRecent`). Combining `collection_predicate` with
  `text_predicate` or `entity_predicate`, or querying it with `sort_order = 2`,
  returns zero items or `HTTP 500`.
- `entity_predicate` (`3.1`) accepts Knowledge Graph MIDs resolved via
  `PhotosGetSearchAutoComplete` and composes with a single `text_predicate`
  (`19`) under `StructuredSearchQuery`.
