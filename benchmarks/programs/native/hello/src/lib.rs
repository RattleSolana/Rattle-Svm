//! hello, with solana-program's entrypoint.

use solana_program::{account_info::AccountInfo, entrypoint, entrypoint::ProgramResult, log::sol_log, pubkey::Pubkey};

entrypoint!(process);

fn process(_program_id: &Pubkey, _accounts: &[AccountInfo], _data: &[u8]) -> ProgramResult {
    sol_log("hello from Rattle");
    Ok(())
}
