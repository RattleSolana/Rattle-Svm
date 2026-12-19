//! hello, minimal: pinocchio, no_std, no allocator.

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

fn process(_program_id: &Address, _accounts: &mut [AccountView], _data: &[u8]) -> ProgramResult {
    let _ = log_64;
    log("hello from Rattle");
    Ok(())
}
