//! counter, minimal: pinocchio, no_std, no allocator. Mirrors examples/counter.rt.

#![no_std]

#[allow(unused_imports)]
use pinocchio::{
    error::ProgramError, no_allocator, nostd_panic_handler, program_entrypoint,
    syscalls::{sol_log_, sol_log_64_}, AccountView, Address, ProgramResult,
};

program_entrypoint!(process);
no_allocator!();
nostd_panic_handler!();

fn log(s: &str) {
    unsafe { sol_log_(s.as_ptr(), s.len() as u64) };
}

fn log_64(a: u64, b: u64, c: u64, d: u64, e: u64) {
    unsafe { sol_log_64_(a, b, c, d, e) };
}

fn process(program_id: &Address, accounts: &mut [AccountView], _data: &[u8]) -> ProgramResult {
    if accounts.len() != 1 {
        return Err(ProgramError::Custom(1));
    }
    let counter = &mut accounts[0];
    if !counter.is_writable() {
        return Err(ProgramError::Custom(2));
    }
    if !counter.owned_by(program_id) {
        return Err(ProgramError::Custom(3));
    }
    let mut data = counter.try_borrow_mut()?;
    if data.len() < 8 {
        return Err(ProgramError::Custom(4));
    }
    let count = u64::from_le_bytes(data[..8].try_into().unwrap()) + 1;
    data[..8].copy_from_slice(&count.to_le_bytes());
    log("count is now");
    log_64(count, 0, 0, 0, 0);
    Ok(())
}
