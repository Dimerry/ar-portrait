//! On-demand duplicate detection for the Web album.
//!
//! Exact duplicates use the upload sha256. Similar photos use a 64-bit
//! difference hash (dHash) computed from cached 64px thumbnails. Nothing is
//! precomputed or scheduled: the scan only runs when the user asks for it.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use axum::extract::State;
use axum::Json;
use futures_util::stream::{self, StreamExt};
use serde::Serialize;

use crate::auth::AuthUser;
use crate::error::ApiResult;
use crate::routes::items::Item;
use crate::AppState;

/// Max Hamming distance between dHash values considered "similar".
const SIMILAR_HAMMING: u32 = 6;
/// Thumbnail width used for hashing (cached under media/.thumbs).
const HASH_THUMB_W: u32 = 64;
/// Concurrent ffmpeg thumbnail jobs.
const HASH_CONCURRENCY: usize = 4;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicatesResp {
    /// Groups of byte-identical images (same sha256).
    pub exact: Vec<Vec<Item>>,
    /// Groups of perceptually similar images.
    pub similar: Vec<Vec<Item>>,
}

/// dHash: 9x8 grayscale, one bit per horizontal neighbour comparison.
fn dhash(path: &Path) -> anyhow::Result<u64> {
    let img = image::open(path)?.grayscale();
    let small = image::imageops::resize(&img, 9, 8, image::imageops::FilterType::Triangle);
    let mut hash = 0u64;
    let mut bit = 0;
    for y in 0..8 {
        for x in 0..8 {
            if small.get_pixel(x, y)[0] > small.get_pixel(x + 1, y)[0] {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    Ok(hash)
}

/// Greedy grouping: each group is everything within `threshold` of its first
/// unused item. No transitive chaining, so one loose item cannot merge two
/// otherwise unrelated groups.
fn group_hashes(hashes: &[(usize, u64)], threshold: u32) -> Vec<Vec<usize>> {
    let mut used = vec![false; hashes.len()];
    let mut out = Vec::new();
    for a in 0..hashes.len() {
        if used[a] {
            continue;
        }
        used[a] = true;
        let mut group = vec![hashes[a].0];
        for b in a + 1..hashes.len() {
            if used[b] {
                continue;
            }
            if (hashes[a].1 ^ hashes[b].1).count_ones() <= threshold {
                used[b] = true;
                group.push(hashes[b].0);
            }
        }
        if group.len() > 1 {
            out.push(group);
        }
    }
    out
}

/// GET /api/v1/items/duplicates
pub async fn list(State(st): State<AppState>, user: AuthUser) -> ApiResult<Json<DuplicatesResp>> {
    let sql = format!(
        "SELECT {COLS} FROM items WHERE owner_id=?1 AND deleted_at IS NULL \
         AND status='ready' AND image_name <> '' ORDER BY created_at DESC",
        COLS = crate::routes::items::COLS
    );
    let items: Vec<Item> = sqlx::query_as(&sql)
        .bind(&user.id)
        .fetch_all(&st.pool)
        .await?;
    if items.is_empty() {
        return Ok(Json(DuplicatesResp {
            exact: Vec::new(),
            similar: Vec::new(),
        }));
    }

    // 1. Exact duplicates by upload hash.
    let mut by_sha: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, it) in items.iter().enumerate() {
        if let Some(sha) = it.sha256.as_deref().filter(|s| !s.is_empty()) {
            by_sha.entry(sha.to_string()).or_default().push(i);
        }
    }
    let mut exact_idx: Vec<Vec<usize>> =
        by_sha.into_values().filter(|g| g.len() > 1).collect();
    exact_idx.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
    let exact_members: HashSet<usize> = exact_idx.iter().flatten().copied().collect();

    // 2. Similar photos by dHash, excluding exact groups so the same pair
    // does not appear in both sections.
    let candidates: Vec<usize> = (0..items.len())
        .filter(|i| !exact_members.contains(i))
        .collect();
    let hashes: Vec<(usize, u64)> = stream::iter(candidates)
        .map(|i| {
            let name = items[i].image_name.clone();
            let st = &st;
            async move {
                let thumb = crate::transcode::thumbnail(st, &name, HASH_THUMB_W)
                    .await
                    .ok()?;
                tokio::task::spawn_blocking(move || dhash(&thumb))
                    .await
                    .ok()?
                    .ok()
                    .map(|h| (i, h))
            }
        })
        .buffer_unordered(HASH_CONCURRENCY)
        .filter_map(|x| async move { x })
        .collect()
        .await;
    let mut similar_idx = group_hashes(&hashes, SIMILAR_HAMMING);
    similar_idx.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));

    let exact = exact_idx
        .into_iter()
        .map(|g| g.into_iter().map(|i| items[i].clone()).collect())
        .collect();
    let similar = similar_idx
        .into_iter()
        .map(|g| g.into_iter().map(|i| items[i].clone()).collect())
        .collect();
    Ok(Json(DuplicatesResp { exact, similar }))
}

#[cfg(test)]
mod tests {
    use super::group_hashes;

    #[test]
    fn groups_only_within_threshold_of_the_representative() {
        let hashes = vec![
            (0usize, 0b0000_0000u64),
            (1, 0b0000_0011), // distance 2 from 0
            (2, 0b1111_0000), // far from both
            (3, 0b1111_0001), // distance 1 from 2
        ];
        let groups = group_hashes(&hashes, 2);
        assert_eq!(groups, vec![vec![0, 1], vec![2, 3]]);
    }

    #[test]
    fn does_not_chain_through_a_loose_item() {
        // 0-1 and 1-2 are within 2, but 0-2 is not: 1 must not merge them.
        let hashes = vec![(0usize, 0u64), (1, 0b11), (2, 0b1111)];
        let groups = group_hashes(&hashes, 2);
        // 2 is alone and therefore dropped from the response.
        assert_eq!(groups, vec![vec![0, 1]]);
    }
}
