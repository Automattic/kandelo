//! What a thread of a program that is over finds as the code of the signal that
//! its last answer brings (`SIG_SI_CODE`): the reason why it leaves.

/// Another program runs in its place.
pub const RETIRE_EXEC_CODE: u32 = 0x4b455852;
/// The program ended.
pub const RETIRE_EXIT_CODE: u32 = 0x4b455854;
