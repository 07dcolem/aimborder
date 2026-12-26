//! Bounds used by file, image, and IPC checks.

pub const MAX_IPC_BYTES: usize = 8 * 1024;
pub const MAX_CONFIG_BYTES: u64 = 256 * 1024;
pub const MAX_PNG_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_PNG_DIM: u32 = 16_384;
/// Decoded straight-RGBA cap. Dimensions are also capped at [`MAX_PNG_DIM`].
pub const MAX_PNG_DECODED_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_DELAY_MS: u64 = 3_600_000;
pub const MIN_POLL_MS: u64 = 100;
pub const MAX_POLL_MS: u64 = 60_000;
pub const MAX_NAME_LEN: usize = 128;
pub const MAX_PROFILES: usize = 64;
pub const MAX_RULES: usize = 64;
pub const MAX_HYPR_RESPONSE: usize = 1024 * 1024;
pub const MAX_PROC_COMM: usize = 256;
pub const MAX_PROC_CMDLINE: usize = 64 * 1024;
pub const MAX_PROC_PIDS: usize = 8_192;
pub const PRIMARY_WIDTH_MIN: f32 = 0.1;
pub const PRIMARY_WIDTH_MAX: f32 = 25.0;
pub const OUTER_WIDTH_MIN: f32 = 0.0;
pub const OUTER_WIDTH_MAX: f32 = 25.0;
pub const IPC_TIMEOUT_SECS: u64 = 2;
pub const DAEMON_WAIT_SECS: u64 = 2;
