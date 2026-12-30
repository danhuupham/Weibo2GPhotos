-- One bounded batch per account. All decisions derive from the row and album numbers.
WITH RECURSIVE seq(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM seq WHERE n+1 < ?2),
-- Recent batches, older imports across the 72-day chart and two years of backfill.
events AS (
    SELECT n, ?3 - n % 5 - 60 * CASE
        WHEN n < 20 THEN ((n / 5) * 1565 + ?4 * 31) % 4320
        WHEN n < 1200 THEN 4320 + ((n / 5) * 1489 + ?4 * ?4 * 67) % 99360
        ELSE 103680 + ((n / 5) * 269 + ?4 * 307) % 940000
    END AS processed FROM seq
),
base AS MATERIALIZED (
    SELECT n, processed, n % 25 AS slot, (n * 137 + ?4 * 47 + 17) % 101 AS score,
        CASE WHEN ?6 = 1 THEN unixepoch(printf('%04d-06-15', ?7)) - n * 60
             ELSE processed - 3600 END AS taken,
        CASE WHEN ?5 AND n = 0 THEN 'demo-shared'
             WHEN ?5 AND n % 13 = 3 THEN 'missing-' || ?1 || '-' || n
             ELSE printf('demo-%s-%05d',?1,n) END AS id
    FROM events
),
states AS MATERIALIZED (
    SELECT *, CASE
        WHEN ?5 AND slot IN (0,1,2,3,7,9) THEN 'failed'
        WHEN ?5 AND slot IN (4,5,6) THEN 'pending'
        WHEN slot < 16 OR (?8 AND slot <= 18) THEN 'uploaded'
        WHEN slot IN (16,17) THEN 'pending'
        WHEN slot = 18 THEN 'failed'
        WHEN slot = 19 THEN 'duplicate'
        WHEN slot = 20 THEN 'gif'
        WHEN slot = 21 THEN 'no_face'
        WHEN slot = 22 THEN 'multi_face'
        WHEN slot = 23 THEN 'invalid_ratio'
        ELSE 'trashed' END AS state
    FROM base
),
details AS (
    SELECT *, state IN ('uploaded','trashed') AS sent,
        CASE WHEN id='demo-shared' THEN 'HTTP 502: Sample gateway error'
        WHEN state='failed' THEN
            CASE (n + ?4) % 5
                WHEN 0 THEN 'HTTP 503: Service unavailable'
                WHEN 1 THEN 'Connection reset by peer'
                WHEN 2 THEN 'Timeout while fetching the full-size image'
                WHEN 3 THEN 'Live photo video unavailable'
                ELSE 'HTTP 403: Sample media access denied' END
            WHEN state='pending' AND slot IN (5,17) THEN 'HTTP 429: Retry later'
            WHEN state='duplicate' THEN 'Similar frame from the same press shoot'
            WHEN state='trashed' THEN 'trash:retired tour poster'
            WHEN state='uploaded' AND slot=12 THEN 'archive:encore portrait'
            WHEN state='invalid_ratio' THEN 'Wide stage shot outside the selected ratios'
        END AS note
    FROM states
)
INSERT INTO photos(uid,pid,post_id,pic_idx,total_pics,ext,status,taken_at,taken_ts,
    discovered_at,processed_at,uploaded_at,attempts,last_error,phash,width,height,
    face_count,face_confidence,face_x,face_y,face_w,face_h,photo_score,
    live_video_url,live_embedded,live_bytes,final_bytes,media_key,filename,dedup_key,
    caption_status,caption_attempts,is_favorite,updated_at,uploaded_ms,processed_ms,score_sort,note_fold)
SELECT ?1,id,printf('post-%s-%05d',?1,n/5),n%5+1,5,
    CASE WHEN state='gif' THEN '.gif' ELSE '.jpg' END,state,datetime(taken,'unixepoch'),taken,
    datetime(processed-30,'unixepoch'),
    CASE WHEN state<>'pending' THEN datetime(processed,'unixepoch') END,
    CASE WHEN sent THEN datetime(processed,'unixepoch') END,
    CASE WHEN state='failed' THEN 5 WHEN state='pending' AND note IS NOT NULL THEN 2 ELSE 0 END,
    note, CASE WHEN sent OR state='duplicate' THEN
        printf('%016x', ?1 * 1000000007 + (n - 4 * (state='duplicate')) * 2654435761) END,
    CASE WHEN n%3=0 THEN 1800 ELSE 1200 END,
    CASE WHEN n%3=1 THEN 1800 ELSE 1200 END,
    CASE WHEN state='no_face' THEN 0 WHEN state='multi_face' THEN 2 WHEN sent THEN 1 END,
    CASE WHEN sent THEN 0.98 END, CASE WHEN sent THEN 0.38 END, CASE WHEN sent THEN 0.21 END,
    CASE WHEN sent THEN 0.24 END, CASE WHEN sent THEN 0.32 END,score,
    CASE WHEN slot IN (2,8,11) THEN 'https://example.invalid/motion/' || id END,
    sent AND slot IN (2,8),CASE WHEN sent AND slot IN (2,8) THEN 2100000 END,
    CASE WHEN sent THEN 820000 + score * 16000 END,
    CASE WHEN sent OR (?5 AND slot=9) THEN 'media-' || id END,
    id || CASE WHEN state='gif' THEN '.gif' ELSE '.jpg' END,
    CASE WHEN sent THEN 'key-' || id END,
    CASE WHEN sent AND slot=10 THEN 'failed' WHEN sent AND slot<>14 THEN 'applied' ELSE '' END,
    CASE WHEN sent AND slot=10 THEN 2 ELSE 0 END,
    sent AND score>=85,datetime(processed,'unixepoch'),CASE WHEN sent THEN processed*1000 END,
    CASE WHEN state<>'pending' THEN processed*1000 END,nullif(score,0),lower(note)
FROM details
