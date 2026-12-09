//! The bounds of one key rotation, as the server enforces them and the clients check
//! them before anything is sent. They are constants of the protocol, not settings.
//!
//! The server refuses a rotation with more snapshots, or more snapshot ciphertext,
//! with 400 `rotation_too_large`, and a larger body with 413. A removal past them
//! goes without snapshots; an invite is refused.

/// The most snapshots one rotation may carry.
pub const ROTATION_SNAPSHOT_MAX_COUNT: usize = 10_000;
/// The most snapshot ciphertext one rotation may carry, all snapshots together.
pub const ROTATION_SNAPSHOT_MAX_BYTES: usize = 25 * 1024 * 1024;
/// The largest body of `POST /spaces/{id}/rotate-key` and
/// `POST /spaces/{id}/members/{user}/revoke`.
pub const ROTATION_BODY_MAX_BYTES: usize = 32 * 1024 * 1024;

/// The bounds a client checks a rotation against before it is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RotationBounds {
    pub snapshots: usize,
    pub snapshot_bytes: usize,
    pub body_bytes: usize,
}

impl RotationBounds {
    /// The server's bounds; tests use smaller ones.
    pub const SERVER: Self = Self {
        snapshots: ROTATION_SNAPSHOT_MAX_COUNT,
        snapshot_bytes: ROTATION_SNAPSHOT_MAX_BYTES,
        body_bytes: ROTATION_BODY_MAX_BYTES,
    };

    /// Whether a rotation with these snapshot ciphertext lengths, encoded in
    /// `body_len` bytes, is past the bounds of one key change.
    pub fn exceeded(
        &self,
        mut snapshot_ciphertext_lens: impl ExactSizeIterator<Item = usize>,
        body_len: usize,
    ) -> bool {
        if snapshot_ciphertext_lens.len() > self.snapshots || body_len > self.body_bytes {
            return true;
        }
        snapshot_ciphertext_lens
            .try_fold(0usize, |total, len| total.checked_add(len))
            .is_none_or(|total| total > self.snapshot_bytes)
    }
}

/// [`RotationBounds::exceeded`] with the server's bounds.
pub fn exceeds_rotation_bounds(
    snapshot_ciphertext_lens: impl ExactSizeIterator<Item = usize>,
    body_len: usize,
) -> bool {
    RotationBounds::SERVER.exceeded(snapshot_ciphertext_lens, body_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rotation_at_the_bounds_fits() {
        assert!(!exceeds_rotation_bounds(
            std::iter::repeat_n(1, ROTATION_SNAPSHOT_MAX_COUNT),
            ROTATION_BODY_MAX_BYTES
        ));
        assert!(!exceeds_rotation_bounds(
            [ROTATION_SNAPSHOT_MAX_BYTES].into_iter(),
            ROTATION_BODY_MAX_BYTES
        ));
    }

    #[test]
    fn a_rotation_past_any_bound_is_too_large() {
        assert!(exceeds_rotation_bounds(
            std::iter::repeat_n(1, ROTATION_SNAPSHOT_MAX_COUNT + 1),
            1024
        ));
        assert!(exceeds_rotation_bounds(
            [ROTATION_SNAPSHOT_MAX_BYTES, 1].into_iter(),
            1024
        ));
        assert!(exceeds_rotation_bounds(
            [].into_iter(),
            ROTATION_BODY_MAX_BYTES + 1
        ));
    }
}
