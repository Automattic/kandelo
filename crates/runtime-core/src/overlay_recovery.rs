//! Whether a journal generation was overtaken by what it was made of.

/// A journal this long is converted to one with an index before it is mounted.
pub(crate) const CONVERSION_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SourceKind {
    #[default]
    None,
    SelfBound,
    Unsealed,
    Sealed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceVerdict {
    Eligible,
    Stale,
    Superseded,
    Unresolved,
    VerifyDigest,
}

/// What is left of the generation that a sealed one was made of.
#[derive(Clone, Copy, Default)]
pub(crate) struct SourceEvidence {
    pub(crate) kind: SourceKind,
    pub(crate) expected_length: u64,
    pub(crate) observed_length: u64,
    pub(crate) unverified_seal_length: u64,
    pub(crate) has_digest: bool,
    pub(crate) digest_matches: Option<bool>,
    pub(crate) verified_predecessor: bool,
    pub(crate) superseded_predecessor: bool,
    pub(crate) slot_reused: bool,
}

impl SourceEvidence {
    pub(crate) fn classify(&self) -> SourceVerdict {
        match self.kind {
            SourceKind::None => SourceVerdict::Eligible,
            SourceKind::SelfBound => SourceVerdict::Superseded,
            SourceKind::Unsealed => {
                if self.observed_length == 0 {
                    return if self.has_digest { SourceVerdict::Eligible } else { SourceVerdict::Stale };
                }
                if self.observed_length != self.expected_length { return SourceVerdict::Superseded; }
                if !self.has_digest { return SourceVerdict::Eligible; }
                match self.digest_matches {
                    None => SourceVerdict::VerifyDigest,
                    Some(true) => SourceVerdict::Eligible,
                    Some(false) => SourceVerdict::Superseded,
                }
            },
            SourceKind::Sealed => {
                if self.verified_predecessor {
                    return if self.superseded_predecessor || self.observed_length != self.expected_length {
                        SourceVerdict::Superseded
                    } else { SourceVerdict::Eligible };
                }
                if !self.slot_reused && self.unverified_seal_length > 0
                    && self.observed_length > 0 && self.observed_length != self.expected_length
                { SourceVerdict::Unresolved } else { SourceVerdict::Eligible }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_journal_is_compared_by_digest_only_when_needed() {
        use SourceVerdict::*;
        for (has_digest, matches, expected, observed, verdict) in [
            (false, None, 3, 0, Stale), (true, None, 3, 0, Eligible),
            (false, None, 3, 3, Eligible), (true, None, 3, 3, VerifyDigest),
            (true, Some(false), 3, 3, Superseded), (true, Some(true), 3, 3, Eligible),
            (false, None, 3, 4, Superseded), (true, None, 3, 4, Superseded),
            (true, Some(true), 3, 4, Superseded),
        ] {
            let evidence = SourceEvidence {
                kind: SourceKind::Unsealed, expected_length: expected, observed_length: observed,
                has_digest, digest_matches: matches, ..Default::default()
            };
            assert_eq!(evidence.classify(), verdict);
        }
        assert_eq!(SourceEvidence::default().classify(), Eligible);
        assert_eq!(SourceEvidence { kind: SourceKind::SelfBound, ..Default::default() }.classify(), Superseded);
    }

    #[test]
    fn an_ambiguous_sealed_source_is_unresolved() {
        for verified in [false, true] {
            for superseded in [false, true] {
                if superseded && !verified { continue; }
                for reused in [false, true] {
                    for observed in [0, 2, 3, 4] {
                        for seal in [0, 1] {
                            let evidence = SourceEvidence {
                                kind: SourceKind::Sealed, expected_length: 3, observed_length: observed,
                                unverified_seal_length: seal, verified_predecessor: verified,
                                superseded_predecessor: superseded, slot_reused: reused, ..Default::default()
                            };
                            let expected = if verified {
                                if superseded || observed != 3 { SourceVerdict::Superseded } else { SourceVerdict::Eligible }
                            } else if !reused && seal > 0 && observed > 0 && observed != 3 {
                                SourceVerdict::Unresolved
                            } else {
                                SourceVerdict::Eligible
                            };
                            assert_eq!(evidence.classify(), expected);
                        }
                    }
                }
            }
        }
    }
}
