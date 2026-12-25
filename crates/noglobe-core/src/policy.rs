//! Durability policies and what they honestly guarantee.

use serde::{Deserialize, Serialize};

use crate::ValidationError;
use crate::topology::FailureDomainLevel;

/// Upper bound on replicas / shards per chunk; keeps manifests bounded.
pub const MAX_STRIPE_WIDTH: u8 = 32;

/// How a chunk's bytes are made redundant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Redundancy {
    /// `copies` full replicas; a write is acknowledged once `write_quorum`
    /// replicas are durable.
    Replicated { copies: u8, write_quorum: u8 },
    /// Reed-Solomon `data + parity`; acknowledged once `write_quorum` shards
    /// are durable.
    ErasureCoded {
        data: u8,
        parity: u8,
        write_quorum: u8,
    },
}

/// A complete durability policy: redundancy plus the failure-domain level
/// across which replicas/shards must be spread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DurabilityPolicy {
    pub redundancy: Redundancy,
    pub spread: FailureDomainLevel,
}

impl DurabilityPolicy {
    /// Single copy on a single disk. The only policy available on a
    /// single-disk standalone deployment. Tolerates zero failures.
    pub const SINGLE_COPY: Self = Self {
        redundancy: Redundancy::Replicated {
            copies: 1,
            write_quorum: 1,
        },
        spread: FailureDomainLevel::Disk,
    };

    pub fn validate(&self) -> Result<(), ValidationError> {
        let err = |m: String| Err(ValidationError::Policy(m));
        match self.redundancy {
            Redundancy::Replicated {
                copies,
                write_quorum,
            } => {
                if copies == 0 || copies > MAX_STRIPE_WIDTH {
                    return err(format!("copies must be in 1..={MAX_STRIPE_WIDTH}"));
                }
                if write_quorum == 0 || write_quorum > copies {
                    return err("write_quorum must be in 1..=copies".into());
                }
            }
            Redundancy::ErasureCoded {
                data,
                parity,
                write_quorum,
            } => {
                if data < 2 {
                    return err("erasure coding needs at least 2 data shards".into());
                }
                if parity == 0 {
                    return err("erasure coding needs at least 1 parity shard".into());
                }
                if u16::from(data) + u16::from(parity) > u16::from(MAX_STRIPE_WIDTH) {
                    return err(format!("data + parity must be <= {MAX_STRIPE_WIDTH}"));
                }
                if write_quorum <= data || write_quorum > data + parity {
                    return err("write_quorum must be in (data+1)..=(data+parity)".into());
                }
            }
        }
        Ok(())
    }

    /// Number of distinct failure domains (at `spread` level) the stripe
    /// needs at full width.
    #[must_use]
    pub fn width(&self) -> u8 {
        match self.redundancy {
            Redundancy::Replicated { copies, .. } => copies,
            Redundancy::ErasureCoded { data, parity, .. } => data + parity,
        }
    }

    /// Minimum number of replicas/shards that must be durable before a write
    /// is acknowledged.
    #[must_use]
    pub fn write_quorum(&self) -> u8 {
        match self.redundancy {
            Redundancy::Replicated { write_quorum, .. }
            | Redundancy::ErasureCoded { write_quorum, .. } => write_quorum,
        }
    }

    /// Minimum replicas/shards needed to reconstruct the data.
    #[must_use]
    pub fn read_minimum(&self) -> u8 {
        match self.redundancy {
            Redundancy::Replicated { .. } => 1,
            Redundancy::ErasureCoded { data, .. } => data,
        }
    }

    /// Failures (of `spread`-level domains) that an *acknowledged* write is
    /// guaranteed to survive, before any background repair. This is the only
    /// number Noglobe may report as the durability guarantee.
    #[must_use]
    pub fn failures_tolerated_at_ack(&self) -> u8 {
        self.write_quorum() - self.read_minimum()
    }

    /// Failures tolerated once the stripe is at full width (after repair).
    #[must_use]
    pub fn failures_tolerated_at_full_width(&self) -> u8 {
        self.width() - self.read_minimum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(copies: u8, wq: u8) -> DurabilityPolicy {
        DurabilityPolicy {
            redundancy: Redundancy::Replicated {
                copies,
                write_quorum: wq,
            },
            spread: FailureDomainLevel::Host,
        }
    }

    fn ec(data: u8, parity: u8, wq: u8) -> DurabilityPolicy {
        DurabilityPolicy {
            redundancy: Redundancy::ErasureCoded {
                data,
                parity,
                write_quorum: wq,
            },
            spread: FailureDomainLevel::Host,
        }
    }

    #[test]
    fn single_copy_tolerates_nothing() {
        let p = DurabilityPolicy::SINGLE_COPY;
        p.validate().unwrap();
        assert_eq!(p.failures_tolerated_at_ack(), 0);
        assert_eq!(p.failures_tolerated_at_full_width(), 0);
    }

    #[test]
    fn replication_guarantees() {
        let p = rep(3, 2);
        p.validate().unwrap();
        assert_eq!(p.failures_tolerated_at_ack(), 1);
        assert_eq!(p.failures_tolerated_at_full_width(), 2);
        assert!(rep(3, 0).validate().is_err());
        assert!(rep(3, 4).validate().is_err());
        assert!(rep(0, 0).validate().is_err());
    }

    #[test]
    fn ec_guarantees() {
        let p = ec(8, 4, 10);
        p.validate().unwrap();
        assert_eq!(p.failures_tolerated_at_ack(), 2);
        assert_eq!(p.failures_tolerated_at_full_width(), 4);
        assert!(
            ec(8, 4, 8).validate().is_err(),
            "ack at data-only tolerates nothing"
        );
        assert!(ec(8, 0, 8).validate().is_err());
        assert!(ec(1, 1, 2).validate().is_err());
        assert!(ec(30, 4, 31).validate().is_err());
    }
}
