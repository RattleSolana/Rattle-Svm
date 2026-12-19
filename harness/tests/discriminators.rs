//! `S::DISCRIMINATOR`: the number an `Account<S>`'s data must start with,
//! as the generated checks and both IDLs have it, so a program needn't
//! copy it by hand (and can't drift from it).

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

#[repr(C)]
struct Vault { amount: u64 }

#[repr(C)]
struct Pool { fee: u64 }

#[accounts]
struct Nothing {}

#[accounts]
struct Use {
    vault: Account<Vault>,
    #[discriminator(4660)]
    pool: Account<Pool>,
}

const COPY: u64 = Vault::DISCRIMINATOR;

#[instruction(0)]
fn show(a: &Nothing) -> u64 {
    log_u64(Vault::DISCRIMINATOR, Pool::DISCRIMINATOR, COPY, 0, 0);
    0
}

#[instruction(1)]
fn take(a: &Use) -> u64 {
    log_u64(a.vault.amount, a.pool.fee, 0, 0, 0);
    0
}
"#;

fn send(svm: &mut LiteSVM, id: Address, payer: &Keypair, data: Vec<u8>, accounts: Vec<AccountMeta>) -> Result<Vec<String>, String> {
    svm.expire_blockhash();
    let ix = Instruction { program_id: id, accounts, data };
    let tx = Transaction::new(&[payer], Message::new(&[ix], Some(&payer.pubkey())), svm.latest_blockhash());
    svm.send_transaction(tx).map(|m| m.logs).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
}

/// The eight bytes an IDL lists for account type `name`.
fn idl_bytes(idl: &str, name: &str) -> Vec<u64> {
    let at = idl.find(&format!("\"name\": \"{name}\", \"discriminator\": [")).or_else(|| {
        // Spread over lines: the name, then its discriminator.
        let n = idl.find(&format!("\"name\": \"{name}\""))?;
        idl[n..].find("\"discriminator\": [").map(|d| n + d)
    });
    let at = at.unwrap_or_else(|| panic!("no discriminator for `{name}` in\n{idl}"));
    let open = at + idl[at..].find('[').unwrap() + 1;
    let close = open + idl[open..].find(']').unwrap();
    idl[open..close].split(',').map(|b| b.trim().parse().unwrap()).collect()
}

#[test]
fn the_discriminator_const_is_what_is_checked() {
    let elf = rattlec::compile(SRC).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    let payer = Keypair::new();
    svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
    // What the program reads.
    let logs = send(&mut svm, id, &payer, vec![0], vec![]).unwrap();
    let line = logs.iter().find_map(|l| l.strip_prefix("Program log: ")).unwrap();
    let got: Vec<u64> = line.split(", ").map(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).unwrap()).collect();
    let (vault, pool) = (got[0], got[1]);
    assert_eq!(vault, rattlec::accounts::discriminator("Vault"));
    assert_eq!(pool, 4660);
    assert_eq!(got[2], vault, "a `const` given it");
    // Both IDLs say the same.
    let mut none = |_: &str| None;
    let rattle = rattlec::idl_files("main.rt", SRC, &mut none, "d").unwrap();
    let anchor = rattlec::anchor_idl_files("main.rt", SRC, &mut none, "d", "11111111111111111111111111111111").unwrap();
    for idl in [&rattle, &anchor] {
        assert_eq!(idl_bytes(idl, "Vault"), vault.to_le_bytes().map(u64::from).to_vec());
        assert_eq!(idl_bytes(idl, "Pool"), pool.to_le_bytes().map(u64::from).to_vec());
    }
    // The generated checks take accounts that start with them, and only
    // those.
    let mut take = |v: u64, p: u64| {
        let (a, b) = (Address::new_unique(), Address::new_unique());
        for (k, d, x) in [(a, v, 5u64), (b, p, 7)] {
            let data = [d.to_le_bytes(), x.to_le_bytes()].concat();
            svm.set_account(k, Account { lamports: 1_000_000, data, owner: id, executable: false, rent_epoch: 0 }).unwrap();
        }
        send(&mut svm, id, &payer, vec![1], vec![AccountMeta::new_readonly(a, false), AccountMeta::new_readonly(b, false)])
    };
    let logs = take(vault, pool).unwrap();
    assert!(logs.iter().any(|l| l == "Program log: 0x5, 0x7, 0x0, 0x0, 0x0"), "{logs:#?}");
    for (v, p) in [(vault + 1, pool), (vault, pool + 1), (pool, vault)] {
        let e = take(v, p).unwrap_err();
        assert!(e.contains("Custom(2007)"), "{e}");
    }
}

#[test]
fn a_discriminator_that_isnt_one_number_is_refused() {
    let src = "use sol::*;\n#[repr(C)]\nstruct Vault { amount: u64 }\n#[accounts]\nstruct A { #[discriminator(1)] x: Account<Vault>, #[discriminator(2)] y: Account<Vault> }\n#[instruction(0)]\nfn f(a: &A) -> u64 { Vault::DISCRIMINATOR }\n";
    let e = rattlec::compile(src).map(|_| ()).unwrap_err().render();
    assert!(e.contains("`Vault::DISCRIMINATOR` isn't one number: its accounts are checked for `A.x` 0x1, `A.y` 0x2"), "{e}");
    // A struct no account holds: the one its name gives, as Anchor's.
    let src = "use sol::*;\n#[repr(C)]\nstruct Lone { a: u64 }\nfn entrypoint() -> u64 { if Lone::DISCRIMINATOR == 0 { 1 } else { 0 } }\n";
    rattlec::compile(src).unwrap_or_else(|e| panic!("{}", e.render()));
}
