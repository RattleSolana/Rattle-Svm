//! hello, in Anchor.

use anchor_lang::prelude::*;

declare_id!("HU4TqtabuFnyDD9bED7PVfESboBwaDXf99SeYV5wY6Yf");

#[program]
pub mod anchor_hello {
    use super::*;

    pub fn hello(_ctx: Context<Hello>) -> Result<()> {
        msg!("hello from Rattle");
        Ok(())
    }
}

#[derive(Accounts)]
pub struct Hello {}
