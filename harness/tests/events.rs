//! `#[event]` structs and `emit!`: `sol_log_data` with the event's
//! discriminator and its fields packed, as Anchor clients read them.

use litesvm::LiteSVM;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

const SRC: &str = r#"
use sol::*;

#[event]
struct Deposited {
    user: Pubkey,
    amount: u64,
    fee: u16,
    first: bool,
    delta: i32,
    big: u128,
}

#[accounts]
struct Deposit {
    #[signer]
    user: Account,
}

#[instruction(0)]
fn deposit(a: &Deposit, amount: u64) -> u64 {
    let fee: u16 = 7;
    emit!(Deposited {
        user: a.user.key,
        amount: amount * 2,
        fee,
        first: amount > 10,
        delta: -5,
        big: (amount as u128) << 64,
    });
    0
}
"#;

fn base64(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn disc(name: &str) -> [u8; 8] {
    rattle_svm::sha256::digest(format!("event:{name}").as_bytes())[..8].try_into().unwrap()
}

#[test]
fn emit_logs_the_event_as_anchor_does() {
    let elf = rattle_svm::compile(SRC).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    let user = Keypair::new();
    svm.airdrop(&user.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![AccountMeta::new_readonly(user.pubkey(), true)], data: [vec![0u8], 21u64.to_le_bytes().to_vec()].concat() };
    let tx = Transaction::new(&[&user], Message::new(&[ix], Some(&user.pubkey())), svm.latest_blockhash());
    let logs = svm.send_transaction(tx).unwrap_or_else(|e| panic!("{:?} {:#?}", e.err, e.meta.logs)).logs;
    let mut want = disc("Deposited").to_vec();
    want.extend(user.pubkey().as_ref());
    want.extend(42u64.to_le_bytes());
    want.extend(7u16.to_le_bytes());
    want.push(1);
    want.extend((-5i32).to_le_bytes());
    want.extend((21u128 << 64).to_le_bytes());
    let line = format!("Program data: {}", base64(&want));
    assert!(logs.contains(&line), "{line}\n{logs:#?}");
}

#[test]
fn events_are_in_the_idl_and_checked_when_compiled() {
    let json = rattle_svm::idl_files("p.rt", SRC, &mut |_| None, "p").unwrap();
    let d = disc("Deposited").map(|b| b.to_string()).join(", ");
    assert!(json.contains(&format!(r#"{{ "name": "Deposited", "discriminator": [{d}], "fields": [{{ "name": "user", "type": "pubkey" }}, {{ "name": "amount", "type": "u64" }}"#)), "{json}");
    for (from, to, want) in [
        ("        fee,\n        first", "        first: true,\n        fee", "gives `user, amount, first, fee, delta, big`; `Deposited` has `user, amount, fee, first, delta, big`, in that order"),
        ("        fee,\n", "", "gives `user, amount, first, delta, big`"),
        ("    big: u128,\n}", "    big: u128,\n    keys: [u64; 2],\n}", "an event's field is an integer, a `bool` or bytes"),
        ("    user: Pubkey,", "    user: Pubkey,\n    pad: [u8; 1000],", "as an event; at most 1008"),
        ("        fee,\n", "        fee: 70000,\n", ""),
    ] {
        let src = SRC.replace(from, to);
        assert_ne!(src, SRC);
        let e = rattle_svm::compile(&src).err().unwrap_or_else(|| panic!("{to} compiled")).to_string();
        assert!(e.contains(want), "{to}: {e}");
    }
}

#[test]
fn an_event_in_a_module() {
    let root = "use sol::*;\nmod ev;\nfn entrypoint() -> u64 {\n    emit!(ev::Ping { n: 3 });\n    0\n}\n";
    let mut read = |name: &str| name.ends_with("ev.rt").then(|| "#[event]\npub struct Ping { n: u64 }\n".to_string());
    rattle_svm::compile_files("main.rt", root, &mut read, rattle_svm::Options::default()).unwrap_or_else(|e| panic!("{e}"));
}

/// Audit: a byte field takes bytes of its length, not any address (which
/// would log whatever memory follows a shorter buffer); two events of one
/// name in two modules would share a discriminator.
#[test]
fn event_bytes_have_their_length_and_names_are_unique() {
    let e = rattle_svm::compile(&SRC.replace("user: a.user.key,", "user: a.user.key.as_ptr(),")).err().expect("an address for a key").to_string();
    assert!(e.contains("&[u8]"), "{e}");
    // A slice of another length aborts.
    let short = SRC.replace("user: a.user.key,", "user: b\"short\",");
    let elf = rattle_svm::compile(&short).unwrap_or_else(|e| panic!("{e}"));
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &elf).unwrap();
    let user = Keypair::new();
    svm.airdrop(&user.pubkey(), 1_000_000_000).unwrap();
    let ix = Instruction { program_id: id, accounts: vec![AccountMeta::new_readonly(user.pubkey(), true)], data: [vec![0u8], 21u64.to_le_bytes().to_vec()].concat() };
    let tx = Transaction::new(&[&user], Message::new(&[ix], Some(&user.pubkey())), svm.latest_blockhash());
    let e = svm.send_transaction(tx).unwrap_err();
    assert!(e.meta.logs.iter().any(|l| l.contains("`user` must be 32 bytes")), "{:#?}", e.meta.logs);
    let root = "use sol::*;\nmod a;\nmod b;\nfn entrypoint() -> u64 {\n    emit!(a::Ping { n: 3 });\n    emit!(b::Ping { n: 4 });\n    0\n}\n";
    let mut read = |name: &str| (name.ends_with("a.rt") || name.ends_with("b.rt")).then(|| "#[event]\npub struct Ping { n: u64 }\n".to_string());
    let e = rattle_svm::compile_files("main.rt", root, &mut read, rattle_svm::Options::default()).err().expect("two events named Ping").to_string();
    assert!(e.contains("are both events named `Ping`"), "{e}");
    // Also when one module's file is named by `#[path]`.
    let root = "use sol::*;\nmod a;\n#[path = \"other/pings.rt\"]\nmod b;\nfn entrypoint() -> u64 {\n    emit!(a::Ping { n: 3 });\n    emit!(b::Ping { n: 4 });\n    0\n}\n";
    let mut read = |name: &str| (name.ends_with("a.rt") || name.ends_with("pings.rt")).then(|| "#[event]\npub struct Ping { n: u64 }\n".to_string());
    let e = rattle_svm::compile_files("main.rt", root, &mut read, rattle_svm::Options::default()).err().expect("two events named Ping, one by #[path]").to_string();
    assert!(e.contains("are both events named `Ping`"), "{e}");
}
