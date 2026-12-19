//! counter, with solana-program's entrypoint. Mirrors examples/counter.rt.

use solana_program::{
    account_info::AccountInfo, entrypoint, entrypoint::ProgramResult,
    log::{sol_log, sol_log_64}, program_error::ProgramError, pubkey::Pubkey,
};

entrypoint!(process);

fn process(program_id: &Pubkey, accounts: &[AccountInfo], _data: &[u8]) -> ProgramResult {
    if accounts.len() != 1 {
        return Err(ProgramError::Custom(1));
    }
    let counter = &accounts[0];
    if !counter.is_writable {
        return Err(ProgramError::Custom(2));
    }
    if counter.owner != program_id {
        return Err(ProgramError::Custom(3));
    }
    let mut data = counter.try_borrow_mut_data()?;
    if data.len() < 8 {
        return Err(ProgramError::Custom(4));
    }
    // Checked: overflow-checks are on, so adding past u64::MAX aborts.
    let count = u64::from_le_bytes(data[..8].try_into().unwrap()) + 1;
    data[..8].copy_from_slice(&count.to_le_bytes());
    sol_log("count is now");
    sol_log_64(count, 0, 0, 0, 0);
    Ok(())
}
