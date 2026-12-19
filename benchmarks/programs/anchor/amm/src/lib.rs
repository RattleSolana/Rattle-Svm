//! The constant-product AMM, in Anchor, written the Anchor way: a typed pool
//! account, one instruction per action, and Anchor errors. Same maths, checks
//! and logs as examples/amm.rt.

use anchor_lang::prelude::*;
/// The same syscall solana-program's `sol_log_64` makes.
fn sol_log_64(a: u64, b: u64, c: u64, d: u64, e: u64) {
    #[cfg(target_os = "solana")]
    unsafe {
        solana_define_syscall::definitions::sol_log_64_(a, b, c, d, e)
    };
    #[cfg(not(target_os = "solana"))]
    let _ = (a, b, c, d, e);
}

declare_id!("FCuEXpfr8X3b4RukatCvYejbzgVGbKxFzwvV3rkRfAXy");

fn amount_out(amount_in: u64, reserve_in: u64, reserve_out: u64) -> u64 {
    let fee = amount_in / 1000 * 3 + (amount_in % 1000) * 3 / 1000;
    let in_after_fee = amount_in - fee;
    (reserve_out as u128 * in_after_fee as u128 / (reserve_in + in_after_fee) as u128) as u64
}

fn swap(pool: &mut Pool, x_for_y: bool, amount_in: u64, min_out: u64) -> Result<()> {
    require!(amount_in != 0, AmmError::ZeroAmount);
    let (reserve_in, reserve_out) = if x_for_y { (pool.reserve_x, pool.reserve_y) } else { (pool.reserve_y, pool.reserve_x) };
    let out = amount_out(amount_in, reserve_in, reserve_out);
    require!(out != 0 && out < reserve_out, AmmError::NoLiquidity);
    if out < min_out {
        msg!("slippage: would receive");
        sol_log_64(out, min_out, 0, 0, 0);
        return err!(AmmError::Slippage);
    }
    let new_in = reserve_in + amount_in;
    let new_out = reserve_out - out;
    if x_for_y {
        pool.reserve_x = new_in;
        pool.reserve_y = new_out;
    } else {
        pool.reserve_y = new_in;
        pool.reserve_x = new_out;
    }
    msg!("swap: in, out, reserve in, reserve out");
    sol_log_64(amount_in, out, new_in, new_out, 0);
    Ok(())
}

#[program]
pub mod anchor_amm {
    use super::*;

    pub fn init(ctx: Context<Init>, reserve_x: u64, reserve_y: u64) -> Result<()> {
        require!(reserve_x != 0 && reserve_y != 0, AmmError::ZeroAmount);
        let pool = &mut ctx.accounts.pool;
        pool.reserve_x = reserve_x;
        pool.reserve_y = reserve_y;
        msg!("pool initialized: reserve x, reserve y");
        sol_log_64(reserve_x, reserve_y, 0, 0, 0);
        Ok(())
    }

    pub fn swap_x_for_y(ctx: Context<Swap>, amount_in: u64, min_out: u64) -> Result<()> {
        swap(&mut ctx.accounts.pool, true, amount_in, min_out)
    }

    pub fn swap_y_for_x(ctx: Context<Swap>, amount_in: u64, min_out: u64) -> Result<()> {
        swap(&mut ctx.accounts.pool, false, amount_in, min_out)
    }
}

/// `zero`: the account must be this program's, freshly created and not yet
/// initialized; Anchor writes the discriminator.
#[derive(Accounts)]
pub struct Init<'info> {
    #[account(zero)]
    pub pool: Account<'info, Pool>,
}

#[derive(Accounts)]
pub struct Swap<'info> {
    #[account(mut)]
    pub pool: Account<'info, Pool>,
}

#[account]
pub struct Pool {
    pub reserve_x: u64,
    pub reserve_y: u64,
}

#[error_code]
pub enum AmmError {
    #[msg("slippage")]
    Slippage,
    #[msg("zero amount")]
    ZeroAmount,
    #[msg("no liquidity")]
    NoLiquidity,
}
