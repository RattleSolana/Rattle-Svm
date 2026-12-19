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

/// Audit: a custom error that isn't an `#[error]` variant could be 0, and
/// a failed check would then pass; `#[has_one]` compares 32 bytes, so its
/// field must be a key; on an `#[init]` account it would check nothing.
#[test]
fn custom_errors_and_has_one_fields_are_checked() {
    let plain = SRC.replace("#[error]\nenum VaultError", "enum Plain { A, B }\n\n#[error]\nenum VaultError").replace("#[constraint(vault.amount != 99)]", "#[constraint(vault.amount == 12345, Plain::A)]");
    let e = rattle_svm::compile(&plain).err().expect("a plain enum's variant as the error").to_string();
    assert!(e.contains("`Plain::A` isn't a variant of an `#[error]` enum"), "{e}");
    let e = rattle_svm::compile(&SRC.replace("#[error]\nenum VaultError", "const BIG: u64 = 4294967296;\n\n#[error]\nenum VaultError").replace("#[constraint(vault.amount != 99)]", "#[constraint(vault.amount != 99, BIG)]")).err().expect("a constant as the error").to_string();
    assert!(e.contains("isn't a variant of an `#[error]` enum") || e.contains("comes an error, such as"), "{e}");
    // A constant reached by a path, as `limits::BIG`, isn't one either.
    let root = SRC.replace("#[error]\nenum VaultError", "mod limits;\n\n#[error]\nenum VaultError").replace("#[constraint(vault.amount != 99)]", "#[constraint(vault.amount != 99, limits::BIG)]");
    let mut read = |name: &str| name.ends_with("limits.rt").then(|| "pub const BIG: u64 = 4294967296;\n".to_string());
    let e = rattle_svm::compile_files("main.rt", &root, &mut read, rattle_svm::Options::default()).err().expect("a constant past 2^32 as the error").to_string();
    assert!(e.contains("`limits::BIG` isn't a variant of an `#[error]` enum"), "{e}");
    // A module that shadows the enum's name with a constant 0.
    let shadow = SRC
        .replace("#[error]\nenum VaultError", "mod fake {\n    pub mod VaultError {\n        pub const Locked: u64 = 0;\n    }\n}\n\n#[error]\nenum VaultError")
        .replace("#[constraint(vault.amount != 99)]", "#[constraint(vault.amount == 12345, fake::VaultError::Locked)]");
    let e = rattle_svm::compile(&shadow).err().expect("a shadowing module's constant as the error").to_string();
    assert!(e.contains("`fake::VaultError::Locked` isn't a variant of an `#[error]` enum"), "{e}");
    let short = SRC.replace("authority: [u8; 32],\n    amount", "authority: [u8; 8],\n    pad: [u8; 24],\n    amount");
    let e = rattle_svm::compile(&short).err().expect("an 8-byte has_one field").to_string();
    assert!(e.contains("needs its data's `authority` to be a key"), "{e}");
    let init = "use sol::*;\n#[repr(C)]\nstruct V { boss: [u8; 32] }\n#[accounts]\nstruct S {\n    #[signer]\n    boss: Account,\n    #[init]\n    #[writable]\n    #[has_one(boss)]\n    #[seeds(\"v\")]\n    v: Account<V>,\n}\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let e = rattle_svm::compile(init).err().expect("has_one on #[init]").to_string();
    assert!(e.contains("would check data not written yet"), "{e}");
}
