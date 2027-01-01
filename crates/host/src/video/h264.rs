//! Reading H.264 Annex-B streams: NAL units, parameter sets and profile.

use anyhow::{bail, Result};

const NAL_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_AUD: u8 = 9;

/// One NAL unit: where its start code begins, and its bytes without it.
struct Nal<'a> {
    start: usize,
    unit: &'a [u8],
}

impl Nal<'_> {
    fn kind(&self) -> u8 {
        self.unit.first().map_or(0, |b| b & 0x1f)
    }
}

/// Splits `data` at its start codes; bytes before the first one are skipped.
fn nal_units(data: &[u8]) -> Vec<Nal<'_>> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            // A zero before the three-byte code makes it a four-byte one.
            let start = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((start, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends = starts.iter().skip(1).map(|(start, _)| *start).chain([data.len()]);
    starts.iter().zip(ends).map(|(&(start, body), end)| Nal { start, unit: &data[body..end] }).collect()
}

/// Whether the access unit is an IDR picture, where decoding can start.
pub fn has_idr(data: &[u8]) -> bool {
    nal_units(data).iter().any(|nal| nal.kind() == NAL_IDR)
}

/// `(profile_idc, level_idc)` of the first SPS.
pub fn profile_and_level(data: &[u8]) -> Option<(u8, u8)> {
    let sps = nal_units(data).into_iter().find(|nal| nal.kind() == NAL_SPS)?.unit;
    Some((*sps.get(1)?, *sps.get(3)?))
}

/// The latest parameter sets of a stream, for keyframes that lack them.
#[derive(Default)]
pub struct ParameterSets {
    sps: Vec<u8>,
    pps: Vec<u8>,
}

impl ParameterSets {
    /// Keeps the parameter sets found in `data`.
    pub fn remember(&mut self, data: &[u8]) {
        for nal in nal_units(data) {
            match nal.kind() {
                NAL_SPS => self.sps = nal.unit.to_vec(),
                NAL_PPS => self.pps = nal.unit.to_vec(),
                _ => {}
            }
        }
    }

    pub fn is_complete(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    /// The keyframe with an SPS and a PPS, adding the remembered ones if it
    /// lacks either.
    pub fn complete(&self, keyframe: Vec<u8>) -> Result<Vec<u8>> {
        let nals = nal_units(&keyframe);
        let has = |kind| nals.iter().any(|nal| nal.kind() == kind);
        if has(NAL_SPS) && has(NAL_PPS) {
            return Ok(keyframe);
        }
        if !self.is_complete() {
            bail!("keyframe without SPS and PPS, and the encoder gave none");
        }
        // An access unit delimiter has to stay first.
        let at = nals.iter().find(|nal| nal.kind() != NAL_AUD).map_or(0, |nal| nal.start);
        let mut out = keyframe[..at].to_vec();
        for set in [&self.sps, &self.pps] {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(set);
        }
        out.extend_from_slice(&keyframe[at..]);
        Ok(out)
    }
}

/// Whether any slice in `data` is a B slice.
#[cfg(test)]
pub(crate) fn has_b_slice(data: &[u8]) -> bool {
    const NAL_SLICE: u8 = 1;
    nal_units(data).iter().filter(|nal| matches!(nal.kind(), NAL_SLICE | NAL_IDR)).any(|nal| {
        let mut bits = nal.unit[1..].iter().flat_map(|b| (0..8).rev().map(move |i| u32::from(b >> i & 1)));
        // Exp-Golomb `first_mb_in_slice`, then `slice_type`.
        let mut golomb = || {
            let zeros = bits.by_ref().take_while(|bit| *bit == 0).count();
            (1 << zeros | bits.by_ref().take(zeros).fold(0, |v, bit| v << 1 | bit)) - 1
        };
        golomb();
        golomb() % 5 == 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: [u8; 5] = [0x67, 66, 0xC0, 51, 9];
    const PPS: [u8; 2] = [0x68, 7];

    fn stream(units: &[&[u8]]) -> Vec<u8> {
        units.iter().flat_map(|unit| [&[0, 0, 0, 1], *unit].concat()).collect()
    }

    #[test]
    fn finds_idr_and_profile() {
        let key = stream(&[&SPS, &PPS, &[0x65, 1, 2]]);
        assert!(has_idr(&key));
        assert_eq!(profile_and_level(&key), Some((66, 51)));
        // Three-byte start codes, non-IDR slices.
        let delta = [0, 0, 1, 0x41, 1, 0, 0, 1, 0x41, 2];
        assert!(!has_idr(&delta));
        assert_eq!(nal_units(&delta).len(), 2);
        assert_eq!(profile_and_level(&delta), None);
        assert!(!has_idr(&[]));
    }

    #[test]
    fn adds_missing_parameter_sets() {
        let mut sets = ParameterSets::default();
        let idr: &[u8] = &[0x65, 1, 2];
        assert!(sets.complete(stream(&[idr])).is_err());
        sets.remember(&stream(&[&SPS, &PPS]));
        assert_eq!(sets.complete(stream(&[idr])).unwrap(), stream(&[&SPS, &PPS, idr]));
        let delimited = stream(&[&[9, 0xF0], idr]);
        assert_eq!(sets.complete(delimited).unwrap(), stream(&[&[9, 0xF0], &SPS, &PPS, idr]));
        let complete = stream(&[&SPS, &PPS, idr]);
        assert_eq!(sets.complete(complete.clone()).unwrap(), complete);
    }

    #[test]
    fn recognizes_b_slices() {
        // first_mb_in_slice 0 is `1`; slice types 0 `1`, 1 `010`, 6 `00111`, 7 `0001000`.
        assert!(!has_b_slice(&stream(&[&[0x41, 0b1100_0000]])));
        assert!(has_b_slice(&stream(&[&[0x01, 0b1010_0000]])));
        assert!(has_b_slice(&stream(&[&[0x01, 0b1001_1100]])));
        assert!(!has_b_slice(&stream(&[&[0x65, 0b1000_1000]])));
    }
}
