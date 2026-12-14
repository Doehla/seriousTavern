//! Pure cosine similarity (D-5 ruling): no deps, DOM-free, fully
//! deterministic — T5 consumes it for hot-window recall ranking over
//! the plain embedding columns (no vec index exists; flat scan).

/// Cosine similarity of two vectors in `[-1.0, 1.0]` (f64 accumulation
/// over f32 inputs for precision).
///
/// # Contract
///
/// * Length mismatch is a CALLER BUG — the panic is deliberate and
///   deterministic (embeddings share the store-pinned dim, so a
///   mismatch can only come from a bug, never from stored data).
/// * Zero-norm input ⇒ `0.0`: cosine is undefined at zero norm, and
///   "no direction" scores as "no similarity" (the conventional floor;
///   keeps the fn total, no `Result` for a math helper).
/// * The result is clamped to `[-1.0, 1.0]` — f64 rounding can push an
///   otherwise-exact ±1.0 a few ulps out (e.g. `2.0 / (4.0f64.sqrt()
///   * 0.5)` style paths); the clamp restores the mathematical range.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    assert_eq!(
        a.len(),
        b.len(),
        "cosine_similarity: dim mismatch (store-pinned dim violated)"
    );
    let mut dot = 0.0f64;
    let mut norm_a = 0.0f64;
    let mut norm_b = 0.0f64;
    for i in 0..a.len() {
        let x = f64::from(a[i]);
        let y = f64::from(b[i]);
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    (dot / (norm_a * norm_b).sqrt()).clamp(-1.0, 1.0)
}
