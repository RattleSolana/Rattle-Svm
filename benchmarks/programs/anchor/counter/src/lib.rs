//! counter, in Anchor, written the Anchor way: a typed account with its
//! discriminator, and Anchor's checks of owner, type and writability.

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

declare_id!("F3rPRrqDWob4jYzJMKCeJCm9qK8zQSRbMHctKKGijXSm");

#[program]
pub mod anchor_counter {
    use super::*;

    pub fn increment(ctx: Context<Increment>) -> Result<()> {
        // Checked: overflow-checks are on, so adding past u64::MAX aborts.
        let count = ctx.accounts.counter.count + 1;
        ctx.accounts.counter.count = count;
        msg!("count is now");
        sol_log_64(count, 0, 0, 0, 0);
        Ok(())
    }
}

#[derive(Accounts)]
pub struct Increment<'info> {
    #[account(mut)]
    pub counter: Account<'info, Counter>,
}

#[account]
pub struct Counter {
    pub count: u64,
}
