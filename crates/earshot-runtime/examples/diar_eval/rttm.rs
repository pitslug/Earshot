//! The AMI RTTM reader of `diar_eval` (`accept m3`), shared by path with `m2_prod --in-person`
//! (`accept m10`, T10.6c): one parser for every DER that reads the pinned AMI RTTMs.

use earshot_core::metrics::der::Turn;

/// Parses an RTTM of `meeting`: `SPEAKER <file> <chan> <start> <dur> <NA> <NA> <name> ...`.
/// Zero-duration turns are skipped (pyannote drops empty segments).
///
/// # Errors
/// A line that is not a SPEAKER line of `meeting`, a non-finite or negative time, or no turn.
pub fn parse_rttm(text: &str, meeting: &str) -> Result<Vec<Turn>, String> {
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 8 || f[0] != "SPEAKER" {
            return Err(format!("RTTM line `{line}` is not a SPEAKER line"));
        }
        if f[1] != meeting {
            return Err(format!("RTTM line `{line}` is not for {meeting}"));
        }
        let start: f64 = f[3]
            .parse()
            .map_err(|e| format!("RTTM start in `{line}`: {e}"))?;
        let dur: f64 = f[4]
            .parse()
            .map_err(|e| format!("RTTM duration in `{line}`: {e}"))?;
        if !start.is_finite() || !dur.is_finite() || start < 0.0 || dur < 0.0 {
            return Err(format!("RTTM line `{line}` has a bad span"));
        }
        if dur > 0.0 {
            out.push(Turn::new(start, start + dur, f[7]));
        }
    }
    if out.is_empty() {
        return Err(format!("RTTM for {meeting} has no turns"));
    }
    Ok(out)
}
