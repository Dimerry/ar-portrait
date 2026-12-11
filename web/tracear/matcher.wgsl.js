// WebGPU Hamming matcher shader, shared by the worker and the
// browser parity bench. One workgroup per query descriptor.
export const MATCH_WGSL = `
struct Params { t: u32, max_dist: u32, ratio: f32, r2: f32 };
@group(0) @binding(0) var<storage, read> qdesc: array<u32>;
@group(0) @binding(1) var<storage, read> tdesc: array<u32>;
@group(0) @binding(2) var<storage, read> tpos: array<f32>;
@group(0) @binding(3) var<storage, read_write> out: array<u32>;
@group(0) @binding(4) var<uniform> params: Params;

// WGSL has no u64: keep distance and index in separate u32 arrays and
// reduce both together (ties go to the lower index, like the CPU loop).
var<workgroup> best_dist: array<u32, 256>;
var<workgroup> best_idx: array<u32, 256>;
var<workgroup> second_val: array<u32, 256>;

fn hamming(qi: u32, ti: u32) -> u32 {
  var d = 0u;
  let qb = qi * 8u;
  let tb = ti * 8u;
  for (var w = 0u; w < 8u; w = w + 1u) {
    d = d + countOneBits(qdesc[qb + w] ^ tdesc[tb + w]);
  }
  return d;
}

@compute @workgroup_size(256)
fn main(@builtin(workgroup_id) wid: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>) {
  let qi = wid.x;
  var bd = 0xffffffffu;
  var bi = 0xffffffffu;
  for (var ti = lid.x; ti < params.t; ti = ti + 256u) {
    let d = hamming(qi, ti);
    if (d < bd || (d == bd && ti < bi)) { bd = d; bi = ti; }
  }
  best_dist[lid.x] = bd;
  best_idx[lid.x] = bi;
  workgroupBarrier();
  for (var stride = 128u; stride > 0u; stride = stride >> 1u) {
    if (lid.x < stride) {
      let d2 = best_dist[lid.x + stride];
      let i2 = best_idx[lid.x + stride];
      if (d2 < best_dist[lid.x] || (d2 == best_dist[lid.x] && i2 < best_idx[lid.x])) {
        best_dist[lid.x] = d2;
        best_idx[lid.x] = i2;
      }
    }
    workgroupBarrier();
  }
  let best_d = best_dist[0];
  let best_i = best_idx[0];
  let bx = tpos[best_i * 2u];
  let by = tpos[best_i * 2u + 1u];
  var s = 0xffffffffu;
  for (var ti = lid.x; ti < params.t; ti = ti + 256u) {
    let dx = tpos[ti * 2u] - bx;
    let dy = tpos[ti * 2u + 1u] - by;
    if (dx * dx + dy * dy <= params.r2) { continue; }
    s = min(s, hamming(qi, ti));
  }
  second_val[lid.x] = s;
  workgroupBarrier();
  for (var stride = 128u; stride > 0u; stride = stride >> 1u) {
    if (lid.x < stride) {
      second_val[lid.x] = min(second_val[lid.x], second_val[lid.x + stride]);
    }
    workgroupBarrier();
  }
  if (lid.x == 0u) {
    var accepted = 0u;
    let sec = second_val[0];
    if (best_d <= params.max_dist && (sec == 0xffffffffu || f32(best_d) < params.ratio * f32(sec))) {
      accepted = 1u;
    }
    out[qi * 3u] = accepted;
    out[qi * 3u + 1u] = best_i;
    out[qi * 3u + 2u] = best_d;
  }
}
`;
