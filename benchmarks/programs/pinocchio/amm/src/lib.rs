//! The constant-product AMM, minimal: pinocchio, no_std, no allocator.
//! Mirrors examples/amm.rt: same layout, instructions, errors and logs.

#![no_std]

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

const UNKNOWN_INSTRUCTION: u32 = 1;
const NOT_OWNED: u32 = 2;
const ALREADY_INITIALIZED: u32 = 3;
const NOT_INITIALIZED: u32 = 4;
const SLIPPAGE: u32 = 5;
const ZERO_AMOUNT: u32 = 6;
const NO_LIQUIDITY: u32 = 7;
const BAD_INPUT: u32 = 8;

fn word(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

fn amount_out(amount_in: u64, reserve_in: u64, reserve_out: u64) -> u64 {
    let fee = amount_in / 1000 * 3 + (amount_in % 1000) * 3 / 1000;
    let in_after_fee = amount_in - fee;
    (reserve_out as u128 * in_after_fee as u128 / (reserve_in + in_after_fee) as u128) as u64
}

fn process(program_id: &Address, accounts: &mut [AccountView], data: &[u8]) -> ProgramResult {
    let err = |e| Err(ProgramError::Custom(e));
    if accounts.len() != 1 || !accounts[0].is_writable() || data.len() != 24 {
        return err(BAD_INPUT);
    }
    let pool = &mut accounts[0];
    if !pool.owned_by(program_id) {
        return err(NOT_OWNED);
    }
    let mut d = pool.try_borrow_mut()?;
    if d.len() < 24 {
        return err(BAD_INPUT);
    }
    let (tag, a, b) = (word(data, 0), word(data, 8), word(data, 16));
    let initialized = word(&d, 0) != 0;
    if tag == 0 {
        if initialized {
            return err(ALREADY_INITIALIZED);
        }
        if a == 0 || b == 0 {
            return err(ZERO_AMOUNT);
        }
        d[8..16].copy_from_slice(&a.to_le_bytes());
        d[16..24].copy_from_slice(&b.to_le_bytes());
        d[0..8].copy_from_slice(&1u64.to_le_bytes());
        log("pool initialized: reserve x, reserve y");
        log_64(a, b, 0, 0, 0);
        return Ok(());
    }
    if !initialized {
        return err(NOT_INITIALIZED);
    }
    let (in_at, out_at) = match tag {
        1 => (8, 16),
        2 => (16, 8),
        _ => return err(UNKNOWN_INSTRUCTION),
    };
    let (amount_in, min_out) = (a, b);
    if amount_in == 0 {
        return err(ZERO_AMOUNT);
    }
    let (reserve_in, reserve_out) = (word(&d, in_at), word(&d, out_at));
    let out = amount_out(amount_in, reserve_in, reserve_out);
    if out == 0 || out >= reserve_out {
        return err(NO_LIQUIDITY);
    }
    if out < min_out {
        log("slippage: would receive");
        log_64(out, min_out, 0, 0, 0);
        return err(SLIPPAGE);
    }
    let new_in = reserve_in + amount_in;
    let new_out = reserve_out - out;
    d[in_at..in_at + 8].copy_from_slice(&new_in.to_le_bytes());
    d[out_at..out_at + 8].copy_from_slice(&new_out.to_le_bytes());
    log("swap: in, out, reserve in, reserve out");
    log_64(amount_in, out, new_in, new_out, 0);
    Ok(())
}
