pub mod common;
pub mod migration_errors;
pub(crate) mod schema_utils;
pub mod setup;

use migration_errors::MigrationError;
use scylla::statement::{Consistency, SerialConsistency};

pub const METADATA_KEYSPACE: &str = "scylla_rs_migrate";

/// Longest keyspace name Cassandra and ScyllaDB accept.
const MAX_KEYSPACE_NAME_LEN: usize = 48;

/// Consistency used for every read and write of the migration metadata tables, including
/// the lightweight transactions behind the migration lock.
///
/// Every metadata statement uses the same level, so reads always observe earlier writes.
/// Set it with [`Session::with_metadata_consistency`][crate::Session::with_metadata_consistency].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[non_exhaustive]
pub enum MetadataConsistency {
    /// `QUORUM` with `SERIAL` for lightweight transactions. Safe wherever the instances that
    /// run migrations are located.
    #[default]
    Quorum,
    /// `LOCAL_QUORUM` with `LOCAL_SERIAL` for lightweight transactions. Lower latency, but
    /// only safe when every instance that runs migrations is in the same datacenter: the
    /// lock is not exclusive across datacenters at this level.
    LocalQuorum,
}

impl MetadataConsistency {
    pub(crate) fn consistency(self) -> Consistency {
        match self {
            Self::Quorum => Consistency::Quorum,
            Self::LocalQuorum => Consistency::LocalQuorum,
        }
    }

    pub(crate) fn serial(self) -> SerialConsistency {
        match self {
            Self::Quorum => SerialConsistency::Serial,
            Self::LocalQuorum => SerialConsistency::LocalSerial,
        }
    }
}

/// Validates a keyspace name before it is used in any statement.
///
/// Names are interpolated unquoted into CQL, where unquoted identifiers are case-insensitive
/// and folded to lowercase. Requiring lowercase letters, digits and underscores, starting
/// with a letter, keeps the name the database stores identical to the one passed in and
/// rules out CQL injection.
pub(crate) fn validate_keyspace_name(name: &str) -> Result<(), MigrationError> {
    let mut chars = name.chars();
    let valid = name.len() <= MAX_KEYSPACE_NAME_LEN
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(MigrationError::InvalidKeyspaceName(name.to_owned()))
    }
}

/// Validates both the application keyspace and the metadata keyspace names.
pub(crate) fn validate_keyspaces(keyspace: &str, metadata_keyspace: &str) -> Result<(), MigrationError> {
    validate_keyspace_name(keyspace)?;
    validate_keyspace_name(metadata_keyspace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("scylla_rs_migrate")]
    #[case("my_project_meta")]
    #[case("a")]
    #[case("ks_2024")]
    #[case("a23456789012345678901234567890123456789012345678")]
    fn accepts_valid_keyspace_names(#[case] name: &str) {
        // Given
        let candidate = name;

        // When
        let result = validate_keyspace_name(candidate);

        // Then
        assert!(result.is_ok(), "{candidate:?} should be valid");
    }

    #[rstest]
    #[case("")]
    #[case("Meta123")]
    #[case("myKeyspace")]
    #[case("1keyspace")]
    #[case("_keyspace")]
    #[case("my-project")]
    #[case("my.keyspace")]
    #[case("ks; DROP TABLE")]
    #[case("\"quoted\"")]
    #[case("café")]
    #[case("a234567890123456789012345678901234567890123456789")]
    fn rejects_invalid_keyspace_names(#[case] name: &str) {
        // Given
        let candidate = name;

        // When
        let result = validate_keyspace_name(candidate);

        // Then
        assert!(
            matches!(result, Err(MigrationError::InvalidKeyspaceName(ref n)) if n == candidate),
            "{candidate:?} should be rejected"
        );
    }

    #[test]
    fn validate_keyspaces_checks_both_names() {
        // Given
        let (keyspace, metadata_keyspace) = ("app", "Meta");

        // When
        let result = validate_keyspaces(keyspace, metadata_keyspace);

        // Then
        assert!(matches!(result, Err(MigrationError::InvalidKeyspaceName(ref n)) if n == "Meta"));
    }

    #[test]
    fn consistency_levels_pair_with_matching_serial_levels() {
        // Given
        let levels = [MetadataConsistency::Quorum, MetadataConsistency::LocalQuorum];

        // When
        let pairs: Vec<_> = levels.iter().map(|l| (l.consistency(), l.serial())).collect();

        // Then
        assert_eq!(
            pairs,
            [
                (Consistency::Quorum, SerialConsistency::Serial),
                (Consistency::LocalQuorum, SerialConsistency::LocalSerial)
            ]
        );
    }
}
