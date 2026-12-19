//! `#[has_one(..)]` and `#[constraint(..)]` on `#[accounts]` fields, and
//! the attacks they stop.

use litesvm::LiteSVM;
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

const SRC: &str = r#"
use sol::*;

#[error]
enum VaultError {
    /// The vault is locked.
    Locked = 6000,
    /// Too much.
    TooMuch,
}

#[repr(C)]
struct Vault {
    authority: [u8; 32],
    amount: u64,
    locked: bool,
}

#[accounts]
struct Withdraw {
    #[signer]
    authority: Account,
    #[writable]
    #[has_one(authority)]
    #[constraint(!vault.locked, VaultError::Locked)]
    #[constraint(vault.amount >= (1 + 0), VaultError::TooMuch)]
    #[constraint(vault_info.lamports > 0)]
    #[constraint(vault.amount != 99)]
    vault: Account<Vault>,
}

#[instruction(0)]
fn withdraw(a: &mut Withdraw, n: u64) -> u64 {
    a.vault.amount -= n;
    0
}
"#;

fn vault_data(authority: &Address, amount: u64, locked: bool) -> Vec<u8> {
    let mut d = rattle_svm::accounts::discriminator("Vault").to_le_bytes().to_vec();
    d.extend(authority.as_ref());
    d.extend(amount.to_le_bytes());
    d.push(locked as u8);
    d.resize(8 + 48, 0);
    d
}

fn run(vault: Vec<u8>, signer: &Keypair, n: u64) -> Result<(), String> {
    let elf = rattle_svm::compile(SRC).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    svm.airdrop(&signer.pubkey(), 1_000_000_000).unwrap();
    let v = Address::new_unique();
    svm.set_account(v, Account { lamports: 1_000_000, data: vault, owner: id, executable: false, rent_epoch: 0 }).unwrap();
    let ix = Instruction {
        program_id: id,
        accounts: vec![AccountMeta::new_readonly(signer.pubkey(), true), AccountMeta::new(v, false)],
        data: [vec![0u8], n.to_le_bytes().to_vec()].concat(),
    };
    let tx = Transaction::new(&[signer], Message::new(&[ix], Some(&signer.pubkey())), svm.latest_blockhash());
    svm.send_transaction(tx).map(|_| ()).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
}

#[test]
fn has_one_and_constraints_hold_before_the_instruction() {
    let owner = Keypair::new();
    run(vault_data(&owner.pubkey(), 10, false), &owner, 3).unwrap();
    // Someone else's signature, on the owner's vault.
    let thief = Keypair::new();
    let e = run(vault_data(&owner.pubkey(), 10, false), &thief, 3).unwrap_err();
    assert!(e.contains("Custom(2017)") && e.contains("its `authority` isn't account `authority`"), "{e}");
    // Each constraint, with its own error, else 2018.
    let e = run(vault_data(&owner.pubkey(), 10, true), &owner, 3).unwrap_err();
    assert!(e.contains("Custom(6000)") && e.contains("error: Locked"), "{e}");
    let e = run(vault_data(&owner.pubkey(), 0, false), &owner, 0).unwrap_err();
    assert!(e.contains("Custom(6001)"), "{e}");
    let e = run(vault_data(&owner.pubkey(), 99, false), &owner, 1).unwrap_err();
    assert!(e.contains("Custom(2018)") && e.contains("a constraint doesn't hold"), "{e}");
}

#[test]
fn has_one_and_constraints_are_checked_when_compiled() {
    let src = |attr: &str| {
        format!("use sol::*;\n#[repr(C)]\nstruct V {{ boss: [u8; 32] }}\n#[accounts]\nstruct S {{\n    #[signer]\n    boss: Account,\n    {attr}\n    v: Account<V>,\n}}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n")
    };
    rattle_svm::compile(&src("#[has_one(boss)]")).unwrap_or_else(|e| panic!("{e}"));
    for (attr, want) in [
        ("#[has_one(chief)]", "names `chief`, which isn't one of its accounts"),
        ("#[has_one(v)]", "is for an `Account<T>` whose `T` has a field"),
        ("#[constraint(v.boss, 7)]", "after the comma comes an error"),
        ("#[constraint()]", "needs a condition"),
    ] {
        let e = rattle_svm::compile(&src(attr)).err().unwrap_or_else(|| panic!("{attr} compiled")).to_string();
        assert!(e.contains(want), "{attr}: {e}");
    }
    let json = rattle_svm::idl_files("p.rt", SRC, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#""hasOne": ["authority"]"#), "{json}");
    assert!(json.contains(r#""code": 2018, "name": "ConstraintFailed""#), "{json}");
}
