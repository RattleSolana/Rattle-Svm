//! `#[accounts]` and `#[instruction]`: examples/amm_accounts.rt in Solana's
//! VM. Its swaps must match the hand-written AMM's formula exactly, and
//! every account check the compiler generates must refuse what it should,
//! with its own error code, and leave the pool untouched.

use litesvm::LiteSVM;
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

fn program(optimize: bool) -> Vec<u8> {
    let path = format!("{}/../examples/amm_accounts.rt", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(&path).unwrap();
    let out = rattlec::compile_with(&src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{path}:{e}"));
    rattlec::elf::write(&out)
}

/// The reference: the same formula in 128-bit Rust.
fn amount_out(amount_in: u64, reserve_in: u64, reserve_out: u64) -> u64 {
    let fee = amount_in / 1000 * 3 + (amount_in % 1000) * 3 / 1000;
    let dx = (amount_in - fee) as u128;
    (reserve_out as u128 * dx / (reserve_in as u128 + dx)) as u64
}

struct Setup {
    svm: LiteSVM,
    id: Address,
    user: Keypair,
    pool: Address,
    /// The pool's key, which signs its `init`.
    pool_key: Keypair,
}

fn setup(optimize: bool) -> Setup {
    let mut svm = LiteSVM::new().with_mainnet_features();
    let id = Address::new_unique();
    svm.add_program(id, &program(optimize)).unwrap();
    let user = Keypair::new();
    svm.airdrop(&user.pubkey(), 10_000_000_000).unwrap();
    let pool_key = Keypair::new();
    let pool = pool_key.pubkey();
    // Not yet initialized: `init` writes `Pool`'s discriminator.
    svm.set_account(pool, Account { lamports: 1_000_000_000, data: vec![0; 32], owner: id, executable: false, rent_epoch: 0 }).unwrap();
    Setup { svm, id, user, pool, pool_key }
}

fn data(tag: u8, a: u64, b: u64) -> Vec<u8> {
    let mut d = vec![tag];
    d.extend_from_slice(&a.to_le_bytes());
    d.extend_from_slice(&b.to_le_bytes());
    d
}

/// Sends one instruction with these accounts; the user always pays.
fn send(s: &mut Setup, accounts: Vec<AccountMeta>, data: Vec<u8>) -> Result<Vec<String>, (String, Vec<String>)> {
    // The pool signs when it is passed as a signer, for `init`.
    let pool_signs = accounts.iter().any(|m| m.pubkey == s.pool && m.is_signer);
    let ix = Instruction { program_id: s.id, accounts, data };
    s.svm.expire_blockhash();
    let signers: Vec<&Keypair> = if pool_signs { vec![&s.user, &s.pool_key] } else { vec![&s.user] };
    let tx = Transaction::new(&signers, Message::new(&[ix], Some(&s.user.pubkey())), s.svm.latest_blockhash());
    s.svm.send_transaction(tx).map(|m| m.logs).map_err(|e| (format!("{:?}", e.err), e.meta.logs))
}

fn usual(s: &Setup) -> Vec<AccountMeta> {
    vec![AccountMeta::new(s.user.pubkey(), true), AccountMeta::new(s.pool, false)]
}

/// The accounts of `init`: the pool signs.
fn init_accounts(s: &Setup) -> Vec<AccountMeta> {
    vec![AccountMeta::new(s.user.pubkey(), true), AccountMeta::new(s.pool, true)]
}

/// Run the guide's actual example, then replace the amount guard with a
/// specification. The signature check should still run in both versions.
#[test]
fn declarations_guide_distinguishes_checks_from_specifications() {
    let guide = include_str!("../../docs/DECLARATIONS.md");
    let checked = guide.split_once("```rust\n").unwrap().1.split_once("```").unwrap().0;
    let specified = checked.replace(
        "-> u64 {\n    if amount == 0 { return PaymentError::ZeroAmount; }",
        "-> u64 requires { amount > 0 } ensures { false } {",
    );
    for (source, guard) in [(checked, true), (specified.as_str(), false)] {
        for optimize in [true, false] {
            let build = rattlec::build_files(
                "pay.rt", source, &mut |_| None, rattlec::Options { optimize }, rattlec::WarningPolicy::Warn,
            ).unwrap();
            assert_eq!(build.warnings.len(), if guard { 0 } else { 2 });
            let mut s = setup(optimize);
            s.svm.add_program(s.id, &rattlec::elf::write(&build.output)).unwrap();
            let payer = AccountMeta::new(s.user.pubkey(), true);
            let unsigned = AccountMeta::new_readonly(s.pool, false);
            let pay = |n: u64| [vec![0], n.to_le_bytes().to_vec()].concat();
            send(&mut s, vec![payer.clone()], pay(1)).unwrap();
            let (e, _) = send(&mut s, vec![unsigned], pay(1)).unwrap_err();
            assert!(e.contains("Custom(2002)"), "{e}");
            let zero = send(&mut s, vec![payer], pay(0));
            if guard {
                let (e, _) = zero.unwrap_err();
                assert!(e.contains("Custom(6000)"), "{e}");
            } else {
                zero.unwrap();
            }
        }
    }
}

/// Run the same one-unit boundary as the source proof and exercise the
/// runtime checks that are outside the solver's model.
#[test]
fn fee_quote_rounds_up_and_rejects_invalid_requests() {
    let source = include_str!("../../examples/fees.rt");
    for optimize in [false, true] {
        let mut s = setup(optimize);
        let viewer = AccountMeta::new(s.user.pubkey(), true);
        let unsigned = AccountMeta::new_readonly(s.pool, false);
        let run = |s: &mut Setup, src: &str| {
            let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap();
            s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
        };
        run(&mut s, source);
        let (err, _) = send(&mut s, vec![unsigned], data(0, 1, 1)).unwrap_err();
        assert!(err.contains("Custom(2002)"), "{err}");
        for rate in [10_001, u64::MAX] {
            let (err, _) = send(&mut s, vec![viewer.clone()], data(0, u64::MAX, rate)).unwrap_err();
            assert!(err.contains("Custom(6000)"), "{err}");
        }
        for amount in [0u64, 1, 2, 9_999, 10_000, 10_001, 1 << 63, u64::MAX] {
            for rate in [0, 1, 25, 5_000, 9_999, 10_000] {
                let logs = send(&mut s, vec![viewer.clone()], data(0, amount, rate)).unwrap();
                let fee = (u128::from(amount) * u128::from(rate)).div_ceil(10_000) as u64;
                let net = amount - fee;
                let want = format!("Program log: {fee:#x}, {net:#x}, {amount:#x}, {rate:#x}, 0x0");
                assert!(logs.contains(&want), "optimize={optimize}, {want}: {logs:?}");
            }
        }

        // An ordinary build can still emit this deliberately incorrect
        // version. Its logged fee differs on the smallest positive input.
        let mut broken = setup(optimize);
        run(&mut broken, &source.replace("remainder > 0", "remainder > 1"));
        let signer = AccountMeta::new(broken.user.pubkey(), true);
        let logs = send(&mut broken, vec![signer], data(0, 1, 1)).unwrap();
        assert!(logs.iter().any(|s| s == "Program log: 0x0, 0x1, 0x1, 0x1, 0x0"), "{logs:?}");
    }
}

/// Check observable behavior separately from the pure source theorems.
#[test]
fn capacity_example_checks_the_signer_and_saturates_at_zero() {
    let source = std::fs::read_to_string("../examples/capacity.rt").unwrap();
    for optimize in [true, false] {
        let out = rattlec::compile_with(&source, rattlec::Options { optimize }).unwrap();
        let mut s = setup(optimize);
        s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
        let viewer = AccountMeta::new(s.user.pubkey(), true);
        let unsigned = AccountMeta::new_readonly(s.pool, false);
        let (err, _) = send(&mut s, vec![unsigned], data(0, 7, 3)).unwrap_err();
        assert!(err.contains("Custom(2002)"), "{err}");
        for capacity in [0u64, 1, 7, 1 << 63, u64::MAX - 1, u64::MAX] {
            for used in [0, 1, 3, capacity, capacity.saturating_add(1), u64::MAX] {
                let logs = send(&mut s, vec![viewer.clone()], data(0, capacity, used)).unwrap();
                let left = capacity.saturating_sub(used);
                let want = format!("Program log: {left:#x}, {capacity:#x}, {used:#x}, 0x0, 0x0");
                assert!(logs.contains(&want), "optimize={optimize}, {want}: {logs:?}");
            }
        }
    }
}

fn reserves(s: &Setup) -> (u64, u64, u64) {
    let d = s.svm.get_account(&s.pool).unwrap().data;
    let word = |i: usize| u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
    assert_eq!(word(0), rattlec::accounts::discriminator("Pool"));
    (word(8), word(16), word(24))
}

#[test]
fn swaps_match_the_formula() {
    for optimize in [true, false] {
        let mut s = setup(optimize);
        let (mut x, mut y) = (1_000_000_000_000u64, 5_000_000_000_000u64);
        let accounts = init_accounts(&s);
        send(&mut s, accounts, data(0, x, y)).unwrap();
        assert_eq!(reserves(&s), (1, x, y));
        let mut r: u64 = 7;
        for i in 0..100 {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            let x_for_y = i % 2 == 0;
            let (rin, rout) = if x_for_y { (x, y) } else { (y, x) };
            let amount = 1 + r % (rin / 10);
            let want = amount_out(amount, rin, rout);
            let accounts = usual(&s);
            send(&mut s, accounts, data(if x_for_y { 1 } else { 2 }, amount, want)).unwrap_or_else(|(e, l)| panic!("swap {i}: {e} {l:#?}"));
            if x_for_y {
                x += amount;
                y -= want;
            } else {
                y += amount;
                x -= want;
            }
            assert_eq!(reserves(&s), (1, x, y), "swap {i}");
        }
        // The program's own errors still come through.
        let want = amount_out(1000, x, y);
        let accounts = usual(&s);
        let (err, logs) = send(&mut s, accounts, data(1, 1000, want + 1)).unwrap_err();
        assert!(err.contains("Custom(5)"), "{err}");
        assert!(logs.iter().any(|l| l == "Program log: error: Slippage"), "{logs:#?}");
    }
}

/// Each generated check: what it refuses, the code, and the log line.
#[test]
fn the_generated_checks_refuse_what_they_should() {
    for optimize in [true, false] {
        let mut s = setup(optimize);
        let accounts = init_accounts(&s);
        send(&mut s, accounts, data(0, 1_000_000, 1_000_000)).unwrap();
        let before = reserves(&s);
        let user = s.user.pubkey();
        let pool = s.pool;

        // An owner other than the program; data too small.
        let foreign = Address::new_unique();
        s.svm.set_account(foreign, Account { lamports: 1_000_000_000, data: vec![0; 24], owner: Address::new_unique(), executable: false, rent_epoch: 0 }).unwrap();
        let small = Address::new_unique();
        s.svm.set_account(small, Account { lamports: 1_000_000_000, data: vec![0; 16], owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
        let blank = Address::new_unique();
        s.svm.set_account(blank, Account { lamports: 1_000_000_000, data: vec![0; 32], owner: s.id, executable: false, rent_epoch: 0 }).unwrap();

        let cases: Vec<(&str, Vec<AccountMeta>, Vec<u8>, u32, &str)> = vec![
            ("too few accounts", vec![AccountMeta::new(user, true)], data(1, 1000, 0), 2000, "needs 2 accounts"),
            ("the pool read-only", vec![AccountMeta::new(user, true), AccountMeta::new_readonly(pool, false)], data(1, 1000, 0), 2003, "account `pool` (1): must be writable"),
            ("someone else's pool", vec![AccountMeta::new(user, true), AccountMeta::new(foreign, false)], data(1, 1000, 0), 2004, "account `pool` (1): not owned by this program"),
            ("a pool too small", vec![AccountMeta::new(user, true), AccountMeta::new(small, false)], data(1, 1000, 0), 2005, "account `pool` (1): data too small"),
            ("a pool never initialized", vec![AccountMeta::new(user, true), AccountMeta::new(blank, false)], data(1, 1000, 0), 2007, "account `pool` (1): wrong discriminator"),
            ("initializing the pool again", init_accounts(&s), data(0, 5, 5), 2014, "account `pool` (1): already initialized"),
            ("the same account twice", vec![AccountMeta::new(user, true), AccountMeta::new(user, true)], data(1, 1000, 0), 2001, "account `pool` (1): passed twice"),
            ("an unknown instruction", usual(&s), data(9, 1000, 0), 100, "unknown instruction"),
            ("too little data", usual(&s), vec![1, 2, 3], 101, "swap_x: the instruction data is too short"),
            ("no data", usual(&s), vec![], 101, "no instruction: the data is empty"),
        ];
        for (what, accounts, d, code, log) in cases {
            let (err, logs) = send(&mut s, accounts, d).expect_err(what);
            assert!(err.contains(&format!("Custom({code})")), "{what}: {err}");
            assert!(logs.iter().any(|l| l.contains(log)), "{what}: {logs:#?}");
            assert_eq!(reserves(&s), before, "{what}");
        }

        // The user as a non-signer: a transaction where someone else pays
        // and the user is passed without signing.
        let payer = Keypair::new();
        s.svm.airdrop(&payer.pubkey(), 1_000_000_000).unwrap();
        let ix = Instruction {
            program_id: s.id,
            accounts: vec![AccountMeta::new_readonly(user, false), AccountMeta::new(pool, false)],
            data: data(1, 1000, 0),
        };
        s.svm.expire_blockhash();
        let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), s.svm.latest_blockhash());
        let e = s.svm.send_transaction(tx).expect_err("a swap the user didn't sign");
        assert!(format!("{:?}", e.err).contains("Custom(2002)"), "{:?}", e.err);
        assert!(e.meta.logs.iter().any(|l| l.contains("account `user` (0): must sign")), "{:#?}", e.meta.logs);
        assert_eq!(reserves(&s), before);

        // Extra accounts after the declared ones are allowed and ignored.
        let mut accounts = usual(&s);
        accounts.push(AccountMeta::new_readonly(foreign, false));
        let want = amount_out(1000, before.1, before.2);
        send(&mut s, accounts, data(1, 1000, want)).unwrap();
    }
}

#[test]
fn a_manual_success_path_must_load_its_accounts() {
    let src = r#"
#[accounts]
struct View { #[signer] viewer: Account }

fn check(input: u64) { let a = View::load(input); }
fn entrypoint(input: u64) -> u64 {
    if sol::load_u64(input) == 0 { return 1; }
    check(input);
    0
}
"#;
    for optimize in [false, true] {
        let build = |program: &str| rattlec::build_files(
            "view.rt", program, &mut |_| None, rattlec::Options { optimize }, rattlec::WarningPolicy::Deny,
        );
        let missed = src.replace("return 1;", "return 0;");
        let error = build(&missed).err().unwrap();
        assert!(error.message.contains("return success without loading"), "{error}");
        let out = build(src).unwrap();
        let mut s = setup(optimize);
        s.svm.add_program(s.id, &rattlec::elf::write(&out.output)).unwrap();
        let viewer = AccountMeta::new(s.user.pubkey(), true);
        let unsigned = AccountMeta::new_readonly(s.pool, false);
        let (error, _) = send(&mut s, vec![], vec![]).unwrap_err();
        assert!(error.contains("Custom(1)"), "{error}");
        let (_, logs) = send(&mut s, vec![unsigned], vec![]).unwrap_err();
        assert!(logs.iter().any(|line| line.contains("failed their checks")), "{logs:?}");
        send(&mut s, vec![viewer], vec![]).unwrap();
    }
}

/// `#[owner("…")]`, `#[address("…")]`, `#[discriminator(N)]`, and loading
/// the accounts by hand with `S::load` in a program's own entry point.
#[test]
fn addresses_owners_discriminators_and_load() {
    let src = r#"use sol::*;
#[repr(C)]
struct Vault { tag: u64, amount: u64 }
#[accounts]
struct Use {
    #[address("11111111111111111111111111111111")]
    system: Account,
    #[owner("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA")]
    token_account: Account,
    #[discriminator(0x5641554c54)]
    vault: Account<Vault>,
}
#[entrypoint]
fn entrypoint(input: u64) -> u64 {
    let a = Use::load(input);
    log_u64(a.vault.amount, a.vault_info.lamports, a.token_account.data_len, 0, 0);
    0
}"#;
    let token_program = Address::from_str_const("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
    for optimize in [true, false] {
        let out = rattlec::compile_with(src, rattlec::Options { optimize }).unwrap_or_else(|e| panic!("{e}"));
        let mut svm = LiteSVM::new().with_mainnet_features();
        let id = Address::new_unique();
        svm.add_program(id, &rattlec::elf::write(&out)).unwrap();
        let payer = Keypair::new();
        svm.airdrop(&payer.pubkey(), 10_000_000_000).unwrap();
        let token = Address::new_unique();
        svm.set_account(token, Account { lamports: 5, data: vec![0; 165], owner: token_program, executable: false, rent_epoch: 0 }).unwrap();
        let fake_token = Address::new_unique();
        svm.set_account(fake_token, Account { lamports: 5, data: vec![0; 165], owner: Address::new_unique(), executable: false, rent_epoch: 0 }).unwrap();
        // The explicit discriminator, then the `Vault`: tag, amount.
        let mut vault_data = 0x5641554c54u64.to_le_bytes().to_vec();
        vault_data.extend_from_slice(&0u64.to_le_bytes());
        vault_data.extend_from_slice(&77u64.to_le_bytes());
        let vault = Address::new_unique();
        svm.set_account(vault, Account { lamports: 9, data: vault_data.clone(), owner: id, executable: false, rent_epoch: 0 }).unwrap();
        vault_data[0] ^= 1;
        let bad_vault = Address::new_unique();
        svm.set_account(bad_vault, Account { lamports: 9, data: vault_data, owner: id, executable: false, rent_epoch: 0 }).unwrap();
        let system = Address::from_str_const("11111111111111111111111111111111");

        let mut send = |accounts: Vec<Address>| {
            let ix = Instruction { program_id: id, accounts: accounts.into_iter().map(|a| AccountMeta::new_readonly(a, false)).collect(), data: vec![] };
            svm.expire_blockhash();
            let tx = Transaction::new(&[&payer], Message::new(&[ix], Some(&payer.pubkey())), svm.latest_blockhash());
            svm.send_transaction(tx).map(|m| m.logs).map_err(|e| e.meta.logs)
        };
        let logs = send(vec![system, token, vault]).unwrap_or_else(|l| panic!("{l:#?}"));
        assert!(logs.iter().any(|l| l == "Program log: 0x4d, 0x9, 0xa5, 0x0, 0x0"), "{logs:#?}");
        // `S::load` aborts on a failed check, after logging which one.
        for (accounts, why) in [
            (vec![token, token, vault], "account `system` (0): must be 11111111111111111111111111111111"),
            (vec![system, fake_token, vault], "account `token_account` (1): must be owned by TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"),
            (vec![system, token, bad_vault], "account `vault` (2): wrong discriminator"),
        ] {
            let logs = send(accounts).expect_err(why);
            assert!(logs.iter().any(|l| l.contains(why)), "{why}: {logs:#?}");
            assert!(logs.iter().any(|l| l.contains("Use: the accounts failed their checks")), "{logs:#?}");
        }
    }
}

/// A client that knows only the IDL: it builds each instruction's data and
/// account list from it, and the program accepts them.
#[test]
fn a_client_built_from_the_idl_works() {
    let path = format!("{}/../examples/amm_accounts.rt", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(&path).unwrap();
    let json = rattlec::idl_files("amm_accounts.rt", &src, &mut |_| None, "amm_accounts").unwrap();
    let idl: serde_json::Value = serde_json::from_str(&json).expect("the IDL is JSON");
    assert_eq!(idl["idl"], "rattle/0.1");
    let pool_size = idl["accounts"][0]["size"].as_u64().unwrap() as usize;
    assert_eq!(pool_size, 24);

    let mut s = setup(true);
    let call = |s: &mut Setup, name: &str, args: &[u64]| {
        let ins = idl["instructions"].as_array().unwrap().iter().find(|i| i["name"] == name).unwrap();
        let mut data = vec![ins["discriminator"].as_u64().unwrap() as u8];
        for (a, v) in ins["args"].as_array().unwrap().iter().zip(args) {
            assert_eq!(a["type"], "u64");
            data.extend_from_slice(&v.to_le_bytes());
        }
        let accounts = ins["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let key = if a["data"] == "Pool" { s.pool } else { s.user.pubkey() };
                let signer = a["signer"].as_bool().unwrap();
                if a["writable"].as_bool().unwrap() { AccountMeta::new(key, signer) } else { AccountMeta::new_readonly(key, signer) }
            })
            .collect();
        send(s, accounts, data)
    };
    call(&mut s, "init", &[1_000_000, 2_000_000]).unwrap();
    let want = amount_out(5000, 1_000_000, 2_000_000);
    call(&mut s, "swap_x", &[5000, want]).unwrap();
    assert_eq!(reserves(&s), (1, 1_005_000, 2_000_000 - want));
    // The error the IDL names for a code is the one the program returns.
    let (err, _) = call(&mut s, "init", &[1, 1]).unwrap_err();
    assert!(err.contains("Custom(2014)"), "{err}");
    let disc: Vec<u8> = idl["accounts"][0]["discriminator"].as_array().unwrap().iter().map(|b| b.as_u64().unwrap() as u8).collect();
    assert_eq!(disc, rattlec::accounts::discriminator("Pool").to_le_bytes());
    let names: Vec<_> = idl["errors"].as_array().unwrap().iter().map(|e| (e["code"].as_u64().unwrap(), e["name"].as_str().unwrap().to_string())).collect();
    assert!(names.contains(&(2003, "NotWritable".to_string())));
    assert!(names.contains(&(2014, "DiscriminatorAlreadySet".to_string())));
    // Each error's doc comment is its message; the generated ones have theirs.
    let msg = |code: u64| idl["errors"].as_array().unwrap().iter().find(|e| e["code"] == code).unwrap()["msg"].as_str().unwrap().to_string();
    assert_eq!(msg(5), "The swap would pay out less than the minimum asked for.");
    assert_eq!(msg(2003), "An account that must be writable was passed read-only");
    assert!(names.contains(&(5, "Slippage".to_string())));
    assert!(names.contains(&(7, "NoLiquidity".to_string())));
}

/// `Pubkey`: a 32-byte field, and an instruction argument read as a
/// 32-byte `&[u8]` over the instruction data; the IDL calls both "pubkey".
#[test]
fn pubkey_fields_and_arguments() {
    let src = r#"use sol::*;
#[repr(C)]
struct Vault { tag: u64, owner: Pubkey }
#[accounts]
struct SetOwner { #[signer] user: Account, #[writable] vault: Account<Vault> }
#[instruction(0)]
fn set_owner(a: &SetOwner, owner: Pubkey, amount: u64) -> u64 {
    memcpy(a.vault.owner.as_ptr(), owner.as_ptr(), owner.len());
    a.vault.tag = amount + owner[31] as u64;
    0
}
"#;
    let json = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#"{ "name": "owner", "type": "pubkey" }"#), "{json}");
    assert!(json.contains(r#"{ "name": "owner", "type": "pubkey", "offset": 8 }"#), "{json}");
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let mut vault = rattlec::accounts::discriminator("Vault").to_le_bytes().to_vec();
    vault.extend_from_slice(&[0; 40]);
    s.svm.set_account(s.pool, Account { lamports: 1_000_000_000, data: vault, owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    let key = Address::new_unique();
    let mut d = vec![0u8];
    d.extend_from_slice(key.as_ref());
    d.extend_from_slice(&7u64.to_le_bytes());
    let accounts = usual(&s);
    send(&mut s, accounts, d).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let data = s.svm.get_account(&s.pool).unwrap().data;
    assert_eq!(&data[16..48], key.as_ref());
    assert_eq!(u64::from_le_bytes(data[8..16].try_into().unwrap()), 7 + key.as_ref()[31] as u64);
}

#[test]
fn seeds_and_token_accounts() {
    let src = r#"use sol::*;
#[repr(C)]
struct Vault { amount: u64 }
#[accounts]
struct Deposit {
    #[signer] user: Account,
    #[seeds("vault", user)] #[writable] vault: Account<Vault>,
    #[mint] mint: Account,
    #[token(mint = mint, authority = user)] from: Account,
}
#[instruction(0)]
fn deposit(a: &Deposit, amount: u64) -> u64 {
    a.vault.amount = a.vault.amount + amount + a.vault_bump * 1000;
    0
}
"#;
    let json = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#""seeds": [{ "const": "vault" }, { "account": "user" }]"#), "{json}");
    assert!(json.contains(r#""token": { "mint": "mint", "authority": "user" }"#), "{json}");
    assert!(json.contains(r#""mint": true"#), "{json}");
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let token_program: Address = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA".parse().unwrap();
    let (vault, bump) = Address::find_program_address(&[b"vault", s.user.pubkey().as_ref()], &s.id);
    let wrong_vault = Address::find_program_address(&[b"vault", Address::new_unique().as_ref()], &s.id).0;
    let (mint, other_mint, from) = (Address::new_unique(), Address::new_unique(), Address::new_unique());
    let account = |data: Vec<u8>, owner: Address| Account { lamports: 1_000_000_000, data, owner, executable: false, rent_epoch: 0 };
    for v in [vault, wrong_vault] {
        let mut d = rattlec::accounts::discriminator("Vault").to_le_bytes().to_vec();
        d.extend_from_slice(&[0; 8]);
        s.svm.set_account(v, account(d, s.id)).unwrap();
    }
    for m in [mint, other_mint] {
        s.svm.set_account(m, account(mint_data(false), token_program)).unwrap();
    }
    let token_data = |m: &Address, owner: &Address| token_data(m, owner, 1, false);
    let user = s.user.pubkey();
    let metas = |vault: Address, mint: Address| vec![AccountMeta::new(user, true), AccountMeta::new(vault, false), AccountMeta::new_readonly(mint, false), AccountMeta::new_readonly(from, false)];
    let mut d = vec![0u8];
    d.extend_from_slice(&5u64.to_le_bytes());
    let code = |r: Result<Vec<String>, (String, Vec<String>)>| match r {
        Ok(_) => 0,
        Err((e, _)) => e.rsplit("Custom(").next().and_then(|t| t.trim_end_matches(')').trim_end_matches(')').parse().ok()).unwrap_or_else(|| panic!("{e}")),
    };

    // The right accounts pass, and the struct holds the canonical bump.
    s.svm.set_account(from, account(token_data(&mint, &user), token_program)).unwrap();
    assert_eq!(code(send(&mut s, metas(vault, mint), d.clone())), 0);
    let amount = u64::from_le_bytes(s.svm.get_account(&vault).unwrap().data[8..16].try_into().unwrap());
    assert_eq!(amount, 5 + bump as u64 * 1000);

    // Someone else's vault.
    assert_eq!(code(send(&mut s, metas(wrong_vault, mint), d.clone())), 2008);
    // A token account of another mint, then of another owner.
    assert_eq!(code(send(&mut s, metas(vault, other_mint), d.clone())), 2009);
    s.svm.set_account(from, account(token_data(&mint, &Address::new_unique()), token_program)).unwrap();
    assert_eq!(code(send(&mut s, metas(vault, mint), d.clone())), 2010);
    // A look-alike the token program doesn't own, then one too small.
    s.svm.set_account(from, account(token_data(&mint, &user), s.id)).unwrap();
    assert_eq!(code(send(&mut s, metas(vault, mint), d.clone())), 2004);
    s.svm.set_account(from, account(token_data(&mint, &user)[..100].to_vec(), token_program)).unwrap();
    assert_eq!(code(send(&mut s, metas(vault, mint), d.clone())), 2011);
    // A mint the token program doesn't own.
    s.svm.set_account(from, account(token_data(&mint, &user), token_program)).unwrap();
    s.svm.set_account(mint, account(mint_data(false), s.id)).unwrap();
    assert_eq!(code(send(&mut s, metas(vault, mint), d.clone())), 2004);

    // Mistakes in the declarations.
    for (bad, want) in [
        (r#"#[seeds("vault", nobody)] vault: Account"#, "names `nobody`"),
        (r#"#[seeds("a\"b")] vault: Account"#, "without escapes"),
        (r#"#[seeds("123456789012345678901234567890123")] vault: Account"#, "at most 32 bytes"),
        (r#"#[token(mint = m, owner = u)] t: Account"#, "takes `mint = account`"),
        (r#"#[token] t: Account<Vault>"#, "a token account or mint is an `Account`"),
        (r#"#[sedes("x")] t: Account"#, "seeds"),
    ] {
        let src = format!("use sol::*;\n#[repr(C)]\nstruct Vault {{ amount: u64 }}\n#[accounts]\nstruct S {{ {bad} }}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n");
        let e = rattlec::compile(&src).err().unwrap_or_else(|| panic!("{bad} compiled"));
        let e = format!("{e} {:?}", e.help);
        assert!(e.contains(want), "{bad}: {e}");
    }
}

/// Runs instruction 0 of `src` with these accounts (the user signing first)
/// and returns the custom error code, or 0.
fn run_with(src: &str, accounts: &[(Address, Account, bool)]) -> u64 {
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let mut metas = vec![AccountMeta::new(s.user.pubkey(), true)];
    for (key, account, writable) in accounts {
        s.svm.set_account(*key, account.clone()).unwrap();
        metas.push(if *writable { AccountMeta::new(*key, false) } else { AccountMeta::new_readonly(*key, false) });
    }
    match send(&mut s, metas, vec![0]) {
        Ok(_) => 0,
        Err((e, logs)) => e.rsplit("Custom(").next().and_then(|t| t.trim_end_matches(')').trim_end_matches(')').parse().ok()).unwrap_or_else(|| panic!("{e} {logs:#?}")),
    }
}

const TOKEN: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
const TOKEN_2022: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";

fn owned(data: Vec<u8>, owner: &str) -> Account {
    Account { lamports: 1_000_000_000, data, owner: owner.parse().unwrap(), executable: false, rent_epoch: 0 }
}

/// An initialized mint's data (82 bytes), or a Token-2022 one with extensions.
fn mint_data(extended: bool) -> Vec<u8> {
    let mut d = vec![0u8; if extended { 170 } else { 82 }];
    d[44] = 6; // decimals
    d[45] = 1; // is_initialized
    if extended {
        d[165] = 1; // AccountType::Mint
    }
    d
}

/// An initialized token account's data (165 bytes), or a Token-2022 one
/// with extensions.
fn token_data(mint: &Address, owner: &Address, state: u8, extended: bool) -> Vec<u8> {
    let mut d = vec![0u8; if extended { 170 } else { 165 }];
    d[0..32].copy_from_slice(mint.as_ref());
    d[32..64].copy_from_slice(owner.as_ref());
    d[108] = state;
    if extended {
        d[165] = 2; // AccountType::Account
    }
    d
}

#[test]
fn a_mint_must_be_a_mint() {
    let src = "use sol::*;\n#[accounts]\nstruct S { #[signer] user: Account, #[mint] mint: Account }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let key = Address::new_unique();
    assert_eq!(run_with(src, &[(key, owned(mint_data(false), TOKEN), false)]), 0);
    assert_eq!(run_with(src, &[(key, owned(mint_data(true), TOKEN_2022), false)]), 0);
    // A token account, whose owner field forges supply, decimals and
    // is_initialized.
    let mut forged = token_data(&Address::new_unique(), &Address::new_unique(), 1, false);
    forged[45] = 1;
    assert_eq!(run_with(src, &[(key, owned(forged, TOKEN), false)]), 2011);
    // A Token-2022 token account with extensions.
    assert_eq!(run_with(src, &[(key, owned(token_data(&key, &key, 1, true), TOKEN_2022), false)]), 2011);
    // An extended mint under the original program, which has no extensions.
    assert_eq!(run_with(src, &[(key, owned(mint_data(true), TOKEN), false)]), 2011);
    // An uninitialized mint.
    let mut blank = mint_data(false);
    blank[45] = 0;
    assert_eq!(run_with(src, &[(key, owned(blank, TOKEN), false)]), 2012);
}

#[test]
fn a_token_account_must_be_a_live_token_account() {
    let src = |extra: &str| {
        format!("use sol::*;\n#[accounts]\nstruct S {{ #[signer] user: Account, #[mint] mint: Account, #[token(mint = mint{extra})] t: Account }}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n")
    };
    let (mint, t) = (Address::new_unique(), Address::new_unique());
    let user = Address::new_unique();
    let ok_mint = (mint, owned(mint_data(false), TOKEN), false);
    let with = |data: Vec<u8>, program: &str| [ok_mint.clone(), (t, owned(data, program), false)];
    assert_eq!(run_with(&src(""), &with(token_data(&mint, &user, 1, false), TOKEN)), 0);
    let t22_mint = (mint, owned(mint_data(true), TOKEN_2022), false);
    assert_eq!(run_with(&src(""), &[t22_mint.clone(), (t, owned(token_data(&mint, &user, 1, true), TOKEN_2022), false)]), 0);
    // A Token-2022 mint with extensions, its first bytes made to look like
    // a token account of the mint.
    let mut fake = mint_data(true);
    fake[0..32].copy_from_slice(mint.as_ref());
    assert_eq!(run_with(&src(""), &with(fake, TOKEN_2022)), 2011);
    // Uninitialized, then frozen (allowed only when asked for).
    assert_eq!(run_with(&src(""), &with(token_data(&mint, &user, 0, false), TOKEN)), 2012);
    assert_eq!(run_with(&src(""), &with(token_data(&mint, &user, 2, false), TOKEN)), 2013);
    assert_eq!(run_with(&src(", allow_frozen"), &with(token_data(&mint, &user, 2, false), TOKEN)), 0);
    // A token account under the other token program than its mint's.
    assert_eq!(run_with(&src(""), &with(token_data(&mint, &user, 1, false), TOKEN_2022)), 2004);
    assert_eq!(run_with(&src(""), &[t22_mint, (t, owned(token_data(&mint, &user, 1, false), TOKEN), false)]), 2004);
}

#[test]
fn a_discriminator_is_never_read_past_the_data() {
    let src = "use sol::*;\n#[repr(C)]\nstruct Tiny { a: u8 }\n#[accounts]\nstruct S { #[signer] user: Account, #[discriminator(5)] t: Account<Tiny> }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let key = Address::new_unique();
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap();
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    s.svm.set_account(key, Account { lamports: 1_000_000_000, data: vec![5], owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    let metas = vec![AccountMeta::new(s.user.pubkey(), true), AccountMeta::new_readonly(key, false)];
    let e = send(&mut s, metas, vec![0]).unwrap_err().0;
    assert!(e.contains("Custom(2005)"), "{e}");
}

#[test]
fn seeds_leave_room_for_the_bump() {
    let seeds = |n: usize| (0..n).map(|i| format!("\"s{i}\"")).collect::<Vec<_>>().join(", ");
    let src = |n: usize| format!("use sol::*;\n#[accounts]\nstruct S {{ #[signer] user: Account, #[seeds({})] p: Account }}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n", seeds(n));
    // 15 seeds and the bump: the runtime's limit of 16.
    assert!(rattlec::compile(&src(15)).is_ok());
    let e = rattlec::compile(&src(16)).err().expect("16 seeds leave no room for the bump");
    assert!(e.to_string().contains("1 to 15 seeds"), "{e}");
}

#[test]
fn error_codes_stay_clear_of_the_generated_ones() {
    let src = |code: u64| {
        format!("use sol::*;\n#[error]\nenum E {{ Fake = {code} }}\n#[accounts]\nstruct S {{ #[signer] user: Account }}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ E::Fake }}\n")
    };
    assert!(rattlec::compile(&src(6000)).is_ok());
    assert!(rattlec::compile(&src(99)).is_ok());
    // A program error that reads as `WrongOwner` or `UnknownInstruction`,
    // success, or one of the runtime's own errors (above 2^32 - 1).
    for code in [2004, 100, 2999, 0, 1 << 32] {
        let e = rattlec::compile(&src(code)).err().unwrap_or_else(|| panic!("{code} compiled"));
        assert!(e.to_string().contains("reserved") || e.to_string().contains("1 to"), "{code}: {e}");
    }
}

#[test]
fn an_account_of_one_type_cannot_pose_as_another() {
    // Two structs of the same size, both in accounts this program owns.
    let src = r#"use sol::*;
#[repr(C)]
struct Config { admin: u64, fee: u64 }
#[repr(C)]
struct Note { author: u64, text: u64 }
#[accounts]
struct S { #[signer] user: Account, config: Account<Config> }
#[instruction(0)]
fn f(a: &S) -> u64 { if a.config.admin == 7 { 0 } else { 9 } }
"#;
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let account = |data: Vec<u8>| Account { lamports: 1_000_000_000, data, owner: s.id, executable: false, rent_epoch: 0 };
    let with_disc = |name: &str, body: &[u64]| {
        let mut d = rattlec::accounts::discriminator(name).to_le_bytes().to_vec();
        for w in body {
            d.extend_from_slice(&w.to_le_bytes());
        }
        d
    };
    let (config, note) = (Address::new_unique(), Address::new_unique());
    s.svm.set_account(config, account(with_disc("Config", &[7, 30]))).unwrap();
    // A note, written by anyone through the program's note instructions,
    // its text where the admin would be.
    s.svm.set_account(note, account(with_disc("Note", &[7, 30]))).unwrap();
    let user = s.user.pubkey();
    let metas = |k: Address| vec![AccountMeta::new(user, true), AccountMeta::new_readonly(k, false)];
    send(&mut s, metas(config), vec![0]).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let e = send(&mut s, metas(note), vec![0]).unwrap_err().0;
    assert!(e.contains("Custom(2007)"), "{e}");
}

#[test]
fn token_2022_extensions_can_be_refused() {
    let src = "use sol::*;\n#[accounts]\nstruct S { #[signer] user: Account, #[mint(no_extensions)] mint: Account, #[token(mint = mint, no_extensions)] t: Account }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let (mint, t, user) = (Address::new_unique(), Address::new_unique(), Address::new_unique());
    let plain = [(mint, owned(mint_data(false), TOKEN_2022), false), (t, owned(token_data(&mint, &user, 1, false), TOKEN_2022), false)];
    assert_eq!(run_with(src, &plain), 0);
    // A mint with extensions (a permanent delegate, a transfer hook, ..).
    let extended_mint = [(mint, owned(mint_data(true), TOKEN_2022), false), plain[1].clone()];
    assert_eq!(run_with(src, &extended_mint), 2011);
    let extended_account = [plain[0].clone(), (t, owned(token_data(&mint, &user, 1, true), TOKEN_2022), false)];
    assert_eq!(run_with(src, &extended_account), 2011);
}

/// `#[seeds(.., args.name)]`: an address derived from instruction
/// arguments, as an escrow's.
#[test]
fn seeds_from_instruction_arguments() {
    let src = r#"use sol::*;
#[repr(C)]
struct Escrow { amount: u64, bump: u64 }
#[accounts]
struct Make {
    #[signer] maker: Account,
    #[seeds("escrow", maker, args.seed, args.taker)] #[init] #[writable] escrow: Account<Escrow>,
}
#[instruction(0)]
fn make(a: &Make, seed: u64, taker: Pubkey, amount: u64) -> u64 {
    a.escrow.amount = amount;
    a.escrow.bump = a.escrow_bump;
    0
}
"#;
    let json = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    assert!(json.contains(r#""seeds": [{ "const": "escrow" }, { "account": "maker" }, { "arg": "seed" }, { "arg": "taker" }]"#), "{json}");
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let maker = s.user.pubkey();
    let taker = Address::new_unique();
    let seed = 0x1234_5678_9abc_def0u64;
    let (escrow, bump) = Address::find_program_address(&[b"escrow", maker.as_ref(), &seed.to_le_bytes(), taker.as_ref()], &s.id);
    let (other, _) = Address::find_program_address(&[b"escrow", maker.as_ref(), &(seed + 1).to_le_bytes(), taker.as_ref()], &s.id);
    for k in [escrow, other] {
        s.svm.set_account(k, Account { lamports: 1_000_000_000, data: vec![0; 24], owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    }
    let data = |seed: u64| [vec![0u8], seed.to_le_bytes().to_vec(), taker.as_ref().to_vec(), 500u64.to_le_bytes().to_vec()].concat();
    let metas = |k: Address| vec![AccountMeta::new(maker, true), AccountMeta::new(k, false)];
    // Another seed's escrow is refused; the right one is made.
    let e = send(&mut s, metas(other), data(seed)).unwrap_err().0;
    assert!(e.contains("Custom(2008)"), "{e}");
    send(&mut s, metas(escrow), data(seed)).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let d = s.svm.get_account(&escrow).unwrap().data;
    assert_eq!(u64::from_le_bytes(d[8..16].try_into().unwrap()), 500);
    assert_eq!(u64::from_le_bytes(d[16..24].try_into().unwrap()), bump as u64);

    // An instruction without the argument doesn't compile.
    let bad = src.replace("seed: u64, taker", "taker");
    let e = rattlec::compile(&bad).err().expect("no `seed` argument").to_string();
    assert!(e.contains("use `args.seed`, which this instruction doesn't take"), "{e}");
}

/// Seeds from a `&str` and a `[u8; N]` argument: their bytes, without
/// Borsh's length prefix, as `find_program_address` takes them.
#[test]
fn seeds_from_string_and_byte_arguments() {
    let src = r#"use sol::*;
#[repr(C)]
struct Profile { amount: u64 }
#[accounts]
struct Make {
    #[signer] user: Account,
    #[seeds("profile", user, args.name, args.salt)] #[writable] profile: Account<Profile>,
}
#[instruction(0)]
fn make(a: &Make, name: &str, salt: [u8; 4], amount: u64) -> u64 {
    a.profile.amount = amount;
    0
}
"#;
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let user = s.user.pubkey();
    let (k, _) = Address::find_program_address(&[b"profile", user.as_ref(), b"alice", &[1, 2, 3, 4]], &s.id);
    let (other, _) = Address::find_program_address(&[b"profile", user.as_ref(), b"alicf", &[1, 2, 3, 4]], &s.id);
    for x in [k, other] {
        let mut data = vec![0u8; 16];
        data[..8].copy_from_slice(&rattlec::accounts::discriminator("Profile").to_le_bytes());
        s.svm.set_account(x, Account { lamports: 1_000_000_000, data, owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    }
    let data = [vec![0u8], 5u32.to_le_bytes().to_vec(), b"alice".to_vec(), vec![1, 2, 3, 4], 9u64.to_le_bytes().to_vec()].concat();
    let metas = |x: Address| vec![AccountMeta::new(user, true), AccountMeta::new(x, false)];
    let e = send(&mut s, metas(other), data.clone()).unwrap_err().0;
    assert!(e.contains("Custom(2008)"), "{e}");
    send(&mut s, metas(k), data).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    assert_eq!(s.svm.get_account(&k).unwrap().data[8], 9);
    // An `Option` can't be a seed.
    let bad = src.replace("name: &str", "name: Option<u64>");
    let e = rattlec::compile(&bad).err().expect("an Option seed").to_string();
    assert!(e.contains("which can't be a seed"), "{e}");
    // Audit L3: a seed longer than 32 bytes is refused with 2008 and a log,
    // not a failed derivation.
    let long = [vec![0u8], 33u32.to_le_bytes().to_vec(), vec![b'a'; 33], vec![1, 2, 3, 4], 9u64.to_le_bytes().to_vec()].concat();
    let (e, logs) = send(&mut s, metas(k), long).unwrap_err();
    assert!(e.contains("Custom(2008)"), "{e}");
    assert!(logs.iter().any(|l| l.contains("account `profile` (1): seed `name` is longer than 32 bytes")), "{logs:#?}");
    // Two variable-length seeds side by side are ambiguous ("ab", "c" and
    // "a", "bc" make the same address): refused.
    let two = src.replace("salt: [u8; 4]", "salt: &[u8]");
    let e = rattlec::compile(&two).err().expect("adjacent variable-length seeds").to_string();
    assert!(e.contains("`name` and `salt` are seeds of varying length side by side"), "{e}");
}

/// Signed instruction arguments: little-endian two's complement, in the IDL
/// as `i8` .. `i128`.
#[test]
fn signed_instruction_arguments() {
    let src = r#"use sol::*;
#[repr(C)]
struct Ledger { balance: i64, wide: i128 }
#[accounts]
struct Apply {
    #[writable] ledger: Account<Ledger>,
}
#[instruction(0)]
fn apply(a: &Apply, delta: i64, small: i8, wide: i128) -> u64 {
    a.ledger.balance = a.ledger.balance + delta * small as i64;
    a.ledger.wide = wide / -2;
    0
}
"#;
    let json = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    for t in [r#""type": "i64""#, r#""type": "i8""#, r#""type": "i128""#] {
        assert!(json.contains(t), "{json}");
    }
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let ledger = Address::new_unique();
    let mut data = vec![0u8; 40];
    data[..8].copy_from_slice(&rattlec::accounts::discriminator("Ledger").to_le_bytes());
    data[8..16].copy_from_slice(&100i64.to_le_bytes());
    s.svm.set_account(ledger, Account { lamports: 1_000_000_000, data, owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    let ix = |delta: i64, small: i8, wide: i128| [vec![0u8], delta.to_le_bytes().to_vec(), vec![small as u8], wide.to_le_bytes().to_vec()].concat();
    send(&mut s, vec![AccountMeta::new(ledger, false)], ix(-30, -3, -7)).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let d = s.svm.get_account(&ledger).unwrap().data;
    assert_eq!(i64::from_le_bytes(d[8..16].try_into().unwrap()), 190);
    assert_eq!(i128::from_le_bytes(d[16..32].try_into().unwrap()), 3);
    // An overflow aborts: i64::MIN * -1.
    let e = send(&mut s, vec![AccountMeta::new(ledger, false)], ix(i64::MIN, -1, 0)).unwrap_err().0;
    assert!(!e.contains("Custom("), "{e}");
}

/// Two `#[accounts]` structs of one name in different modules: each
/// instruction gets its own struct's checks and seeds, and the IDL its
/// accounts.
#[test]
fn same_named_account_structs_stay_apart() {
    let src = r#"use sol::*;
mod a {
    #[accounts]
    pub struct Ctx {
        #[signer] user: Account,
    }
}
mod b {
    #[accounts]
    pub struct Ctx {
        #[signer] user: Account,
        #[seeds("vault", user, args.seed)] #[writable] vault: Account,
    }
}
#[instruction(0)]
fn take(x: &b::Ctx, seed: u64) -> u64 { 0 }
#[instruction(1)]
fn other(x: &a::Ctx) -> u64 { 0 }
"#;
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let user = s.user.pubkey();
    let seed = 77u64;
    let (right, _) = Address::find_program_address(&[b"vault", user.as_ref(), &seed.to_le_bytes()], &s.id);
    // The address the seeds give when the argument reads as empty.
    let (empty, _) = Address::find_program_address(&[b"vault", user.as_ref(), b""], &s.id);
    for k in [right, empty] {
        s.svm.set_account(k, Account { lamports: 1_000_000_000, data: vec![], owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    }
    let data = [vec![0u8], seed.to_le_bytes().to_vec()].concat();
    let e = send(&mut s, vec![AccountMeta::new(user, true), AccountMeta::new(empty, false)], data.clone()).unwrap_err().0;
    assert!(e.contains("Custom(2008)"), "{e}");
    send(&mut s, vec![AccountMeta::new(user, true), AccountMeta::new(right, false)], data).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let json = rattlec::idl_files("p.rt", src, &mut |_| None, "p").unwrap();
    let take = &json[json.find("\"take\"").unwrap()..json.find("\"other\"").unwrap()];
    assert!(take.contains("\"vault\"") && take.contains(r#"{ "arg": "seed" }"#), "{json}");
}

/// A Token-2022 multisig is 355 bytes, and its signer keys, which whoever
/// creates it chooses, cover the bytes a mint or a token account is read
/// at, byte 165 included: it is neither.
#[test]
fn a_token_2022_multisig_is_neither_mint_nor_token_account() {
    // m, n, is_initialized, then 11 signer keys.
    let multisig = |fill: &dyn Fn(&mut Vec<u8>)| {
        let mut d = vec![0u8; 355];
        d[0] = 1;
        d[1] = 11;
        d[2] = 1;
        fill(&mut d);
        d
    };
    let mint_src = "use sol::*;\n#[accounts]\nstruct S { #[signer] user: Account, #[mint] mint: Account }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let key = Address::new_unique();
    let as_mint = multisig(&|d| {
        d[36..44].copy_from_slice(&u64::MAX.to_le_bytes()); // supply
        d[45] = 1;
        d[165] = 1;
    });
    assert_eq!(run_with(mint_src, &[(key, owned(as_mint, TOKEN_2022), false)]), 2011);

    let token_src = "use sol::*;\n#[accounts]\nstruct S { #[signer] user: Account, #[mint] mint: Account, #[token(mint = mint)] t: Account }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let (mint, t, owner) = (Address::new_unique(), Address::new_unique(), Address::new_unique());
    let as_token = multisig(&|d| {
        d[0..32].copy_from_slice(mint.as_ref());
        d[32..64].copy_from_slice(owner.as_ref());
        d[64..72].copy_from_slice(&u64::MAX.to_le_bytes()); // amount
        d[108] = 1;
        d[165] = 2;
    });
    let m = (mint, owned(mint_data(true), TOKEN_2022), false);
    assert_eq!(run_with(token_src, &[m, (t, owned(as_token, TOKEN_2022), false)]), 2011);
}

/// A discriminator of 0 would make every zeroed account a `T` (and let
/// `#[init]` set one up again); one equal to another type's would let that
/// type pose as this one. Neither compiles.
#[test]
fn discriminators_are_never_zero_or_shared() {
    let program = |attrs: &str| {
        format!(
            "use sol::*;\n#[repr(C)]\nstruct Config {{ admin: u64 }}\n#[repr(C)]\nstruct Note {{ text: u64 }}\n#[accounts]\nstruct S {{ #[signer] user: Account, {attrs} #[writable] config: Account<Config>, note: Account<Note> }}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n"
        )
    };
    let fails = |src: &str, want: &str| {
        let e = rattlec::compile(src).err().unwrap_or_else(|| panic!("compiles:\n{src}")).to_string();
        assert!(e.contains(want), "{e}");
    };
    fails(&program("#[discriminator(0)]"), "a discriminator can't be 0");
    let note = rattlec::accounts::discriminator("Note");
    fails(&program(&format!("#[discriminator({note})]")), "`Config` and `Note` would share the discriminator");
    rattlec::compile(&program("#[discriminator(7)]")).unwrap_or_else(|e| panic!("{e}"));
}

/// Two structs of one name in different modules would share the
/// discriminator its name gives, so one could pose as the other: an
/// `Account<T>` of such a name needs its own `#[discriminator]`.
#[test]
fn account_types_of_one_name_need_their_own_discriminators() {
    let src = |attrs: &str| {
        format!(
            "use sol::*;\nmod treasury {{\n    #[repr(C)]\n    pub struct State {{ pub owner: u64 }}\n}}\nmod notes {{\n    #[repr(C)]\n    pub struct State {{ pub text: u64 }}\n}}\n#[accounts]\nstruct S {{ #[signer] user: Account, {attrs} t: Account<treasury::State>, n: Account<notes::State> }}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ 0 }}\n"
        )
    };
    let e = rattlec::compile(&src("")).err().expect("two `State`s share a discriminator").to_string();
    assert!(e.contains("more than one struct is named `State`"), "{e}");
    let ok = src("#[discriminator(1)]").replace("n: Account<notes::State>", "#[discriminator(2)] n: Account<notes::State>");
    rattlec::compile(&ok).unwrap_or_else(|e| panic!("{e}"));
}

/// `#[init]` binds the new account to someone: it signs (a new keypair
/// account, created in the same transaction) or is the address of its
/// seeds. And all its data must be zeros, not only the discriminator's.
#[test]
fn init_needs_a_signer_or_seeds_and_zeroed_data() {
    let src = |attrs: &str| {
        format!("use sol::*;\n#[repr(C)]\nstruct Config {{ admin: u64 }}\n#[accounts]\nstruct S {{ #[signer] user: Account, {attrs} #[init] #[writable] config: Account<Config> }}\n#[instruction(0)]\nfn f(a: &S) -> u64 {{ a.config.admin = 7; 0 }}\n")
    };
    let e = rattlec::compile(&src("")).err().expect("`#[init]` with nothing binding it").to_string();
    assert!(e.contains("`#[init]` needs `#[signer]` or `#[seeds(..)]`"), "{e}");
    let out = rattlec::compile_with(&src("#[signer]"), rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let config = s.pool;
    let metas = vec![AccountMeta::new(s.user.pubkey(), true), AccountMeta::new(config, true)];
    // Its discriminator's bytes zero, but not the rest.
    let mut dirty = vec![0u8; 16];
    dirty[8] = 9;
    s.svm.set_account(config, Account { lamports: 1_000_000_000, data: dirty, owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    let e = send(&mut s, metas.clone(), vec![0]).unwrap_err().0;
    assert!(e.contains("Custom(2014)"), "{e}");
    s.svm.set_account(config, Account { lamports: 1_000_000_000, data: vec![0; 16], owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    send(&mut s, metas, vec![0]).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
}

/// Two `#[error]` enums in different modules can't give one code two
/// meanings: a client reading the code, or the IDL's message for it,
/// couldn't tell them apart.
#[test]
fn error_codes_are_unique_across_modules() {
    let root = "use sol::*;\nmod a;\nmod b;\n#[accounts]\nstruct S { #[signer] user: Account }\n#[instruction(0)]\nfn f(x: &S) -> u64 { 0 }\n";
    let mut read = |name: &str| match name {
        "a.rt" => Some("#[error]\npub enum E {\n    /// Out of funds\n    Broke = 6000,\n}\n".to_string()),
        "b.rt" => Some("#[error]\npub enum F {\n    /// Not allowed\n    Denied = 6000,\n}\n".to_string()),
        _ => None,
    };
    let e = rattlec::compile_files("main.rt", root, &mut read, rattlec::Options::default()).err().expect("6000 twice").to_string();
    assert!(e.contains("error code 6000 is both `Broke` and `Denied`"), "{e}");
}

/// One `#[accounts]` struct used by two instructions: an `args.x` in its
/// seeds has one type in both, so that the IDL and clients derive one
/// address from it.
#[test]
fn a_seed_argument_has_one_type() {
    let src = |t: &str| {
        format!("use sol::*;\n#[accounts]\nstruct S {{ #[signer] user: Account, #[seeds(\"v\", args.x)] v: Account }}\n#[instruction(0)]\nfn f(a: &S, x: u64) -> u64 {{ 0 }}\n#[instruction(1)]\nfn g(a: &S, x: {t}) -> u64 {{ 0 }}\n")
    };
    rattlec::compile(&src("u64")).unwrap_or_else(|e| panic!("{e}"));
    let e = rattlec::compile(&src("u32")).err().expect("`x` a u64 and a u32").to_string();
    assert!(e.contains("is a `u32` here and a `u64` in another instruction"), "{e}");
}

/// Account types are told apart by the struct their name resolves to, not
/// by how it is written: `State` in `mod a` and `State` in `mod b` are two
/// types, and one discriminator for both would let either pose as the
/// other.
#[test]
fn account_types_are_compared_by_what_they_resolve_to() {
    let module = |m: &str, d: &str| {
        format!("mod {m} {{\n    #[repr(C)]\n    pub struct State {{ pub v: u64 }}\n    #[accounts]\n    pub struct Ctx {{ #[signer] user: Account, {d} s: Account<State> }}\n}}\n")
    };
    let src = |da: &str, db: &str| {
        format!("use sol::*;\n{}{}#[instruction(0)]\nfn f(x: &a::Ctx) -> u64 {{ 0 }}\n#[instruction(1)]\nfn g(x: &b::Ctx) -> u64 {{ 0 }}\n", module("a", da), module("b", db))
    };
    let e = rattlec::compile(&src("#[discriminator(5)]", "#[discriminator(5)]")).err().expect("one discriminator for two types").to_string();
    assert!(e.contains("`a::State` and `b::State` would share the discriminator"), "{e}");
    rattlec::compile(&src("#[discriminator(5)]", "#[discriminator(6)]")).unwrap_or_else(|e| panic!("{e}"));
    // One type written two ways is one type.
    let same = "use sol::*;\nmod a {\n    #[repr(C)]\n    pub struct State { pub v: u64 }\n}\nuse a::State;\n#[accounts]\nstruct S { #[signer] user: Account, s: Account<State>, t: Account<a::State> }\n#[instruction(0)]\nfn f(x: &S) -> u64 { 0 }\n";
    rattlec::compile(same).unwrap_or_else(|e| panic!("{e}"));
    // The IDL gives each type the discriminator its accounts are checked for.
    let json = rattlec::idl_files("p.rt", &src("#[discriminator(5)]", "#[discriminator(6)]"), &mut |_| None, "p").unwrap();
    let five = 5u64.to_le_bytes().map(|b| b.to_string()).join(", ");
    let six = 6u64.to_le_bytes().map(|b| b.to_string()).join(", ");
    assert!(json.contains(&format!("\"discriminator\": [{five}]")) && json.contains(&format!("\"discriminator\": [{six}]")), "{json}");
}

/// In a program with `#[instruction]`s, the dispatcher loads the accounts:
/// `S::load` would load them again over the same memory, so it doesn't
/// compile there. And loading records each account's data length where
/// lib/cpi.rt's account walk reads it, so its helpers work on loaded
/// accounts.
#[test]
fn loading_by_hand_and_cpi_helpers_with_instructions() {
    let src = "use sol::*;\n#[accounts]\nstruct S { #[signer] user: Account, v: Account }\nfn again(input: u64) -> u64 { let s = S::load(input); 0 }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let e = rattlec::compile(src).err().expect("S::load beside instructions").to_string();
    assert!(e.contains("`S::load` would load the accounts again"), "{e}");

    let src = "use sol::*;\n#[accounts]\nstruct S { #[signer] user: Account, v: Account }\n#[instruction(0)]\nfn f(a: &S) -> u64 { a.v.original_data_len as u64 }\n";
    let key = Address::new_unique();
    assert_eq!(run_with(src, &[(key, owned(vec![0; 24], TOKEN), false)]), 24);
}

/// In a program with instructions, the loading's own parts and `S::at` on
/// an `#[accounts]` struct don't compile: each would give a struct of
/// accounts without the checks, or load over the instruction's. Nor does
/// an `Account<T>` whose `T` holds a reference or is an `#[accounts]`
/// struct.
#[test]
fn loading_has_one_way_in() {
    let base = "use sol::*;\n#[accounts]\nstruct S { #[signer] user: Account, v: Account }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    for (body, want) in [
        ("fn g() -> u64 { S__try_load() }", "`S__try_load` is the instructions' own loading"),
        ("fn g(input: u64) -> u64 { __rattle_walk(input) }", "names starting with `__` are the compiler's own"),
        ("fn g(input: u64) -> u64 { let s = S::at(input); 0 }", "`S::at`: an `#[accounts]` struct comes only from loading"),
    ] {
        let e = rattlec::compile(&format!("{base}{body}\n")).err().unwrap_or_else(|| panic!("{body} compiled")).to_string();
        assert!(e.contains(want), "{body}: {e}");
    }
    let held = "use sol::*;\n#[repr(C)]\nstruct Inner { x: u64 }\n#[repr(C)]\nstruct Holder { inner: &mut Inner, n: u64 }\n#[accounts]\nstruct S { #[signer] user: Account, #[writable] h: Account<Holder> }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let e = rattlec::compile(held).err().expect("a reference in account data").to_string();
    assert!(e.contains("`Account<Holder>`'s field `inner` is a reference"), "{e}");
    let nested = "use sol::*;\n#[accounts]\nstruct T { #[signer] user: Account }\n#[accounts]\nstruct S { #[signer] user: Account, #[writable] h: Account<T> }\n#[instruction(0)]\nfn f(a: &S) -> u64 { 0 }\n";
    let e = rattlec::compile(nested).err().expect("an #[accounts] struct as data").to_string();
    assert!(e.contains("holds an `#[accounts]` struct"), "{e}");
}

/// A stable interface for libraries (LANGUAGE.md, "For libraries"): the
/// walk table's address, that its second word is set before any handler
/// runs and is 0 in a program without generated loading, and that the walk
/// writes each account's starting data length at its header + 4.
#[test]
fn the_walk_is_a_stable_interface() {
    assert_eq!(rattlec::accounts::WALK_TABLE, 0x3_0000_7df0);
    let src = r#"use sol::*;
#[accounts]
struct A { #[signer] user: Account, data: Account }
#[instruction(0)]
fn f(a: &A) -> u64 {
    if walk_table() != 0x3_0000_7df0 { return 1; }
    if !generated_loading() || load_u64(0x3_0000_7df8) == 0 { return 2; }
    let header = load_u64(walk_table() + 16 + 8);
    if load_u32(header + 4) != 40 || load_u64(header + 80) != 40 { return 3; }
    if a.data.data_len != 40 { return 4; }
    0
}
"#;
    let other = (Address::new_unique(), owned(vec![0; 40], "11111111111111111111111111111111"), false);
    assert_eq!(run_with(src, &[other.clone()]), 0);
    let plain = "use sol::*;\nfn entrypoint(input: u64) -> u64 {\n    if generated_loading() { 5 } else { walk_table() - 0x3_0000_7df0 }\n}\n";
    assert_eq!(run_with(plain, &[other]), 0);
}

/// `List<T, N>` and `[S; N]` in account data, in the VM: a little order
/// book. Each method keeps the length within the capacity, and an account
/// whose stored length is past it (which only bad data can hold) stops the
/// program instead of reading past the list.
#[test]
fn lists_and_arrays_of_structs_in_account_data() {
    let src = r#"use sol::*;
#[repr(C)]
struct Order { price: u64, size: u32, side: bool }
#[repr(C)]
struct Book { admin: Pubkey, orders: List<Order, 4>, makers: List<Pubkey, 4>, best: [Order; 2] }
#[accounts]
struct Use {
    #[signer] #[writable] user: Account,
    #[writable] #[realloc(space = 8 + Book::SIZE + 64, payer = user, zero)] book: Account<Book>,
    #[address("11111111111111111111111111111111")] system: Account,
}
#[instruction(0)]
fn place(a: &Use, price: u64, size: u32) -> u64 {
    let o = a.book.orders.push_zeroed();
    o.price = price;
    o.size = size;
    o.side = true;
    if !a.book.makers.contains(a.user.key) {
        a.book.makers.push(a.user.key);
    }
    if price > a.book.best[0].price {
        a.book.best[1].price = a.book.best[0].price;
        a.book.best[0].price = price;
    }
    0
}
#[instruction(1)]
fn cancel(a: &Use, i: u64) -> u64 {
    a.book.orders.swap_remove(i);
    0
}
#[instruction(2)]
fn total(a: &Use, i: u64) -> u64 {
    let s = a.book.orders.as_slice();
    let mut sum = 0;
    for k in 0..s.len() {
        sum += s[k].price;
    }
    sum + a.book.orders[i].size as u64
}
"#;
    let out = rattlec::compile_with(src, rattlec::Options { optimize: true }).unwrap_or_else(|e| panic!("{e}"));
    let mut s = setup(true);
    s.svm.add_program(s.id, &rattlec::elf::write(&out)).unwrap();
    let user = s.user.pubkey();
    let book = Address::new_unique();
    // `#[realloc]` grows it 64 bytes past the `Book`, zeroed.
    let mut data = vec![0u8; 8 + 272];
    data[..8].copy_from_slice(&rattlec::accounts::discriminator("Book").to_le_bytes());
    s.svm.set_account(book, Account { lamports: 1_000_000_000, data, owner: s.id, executable: false, rent_epoch: 0 }).unwrap();
    let metas = || vec![AccountMeta::new(user, true), AccountMeta::new(book, false), AccountMeta::new_readonly(Address::default(), false)];
    let place = |p: u64, n: u32| [vec![0u8], p.to_le_bytes().to_vec(), n.to_le_bytes().to_vec()].concat();
    let arg = |tag: u8, i: u64| [vec![tag], i.to_le_bytes().to_vec()].concat();
    for (p, n) in [(10, 1), (30, 2), (20, 3)] {
        send(&mut s, metas(), place(p, n)).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    }
    // Book: admin 0..32, orders (len at 32, items at 40, 16 bytes each),
    // makers (len at 104, items at 108), best at 240; 272 bytes.
    let d = s.svm.get_account(&book).unwrap().data;
    assert_eq!(d.len(), 8 + 272 + 64);
    let u32_at = |d: &[u8], o: usize| u32::from_le_bytes(d[8 + o..12 + o].try_into().unwrap());
    let u64_at = |d: &[u8], o: usize| u64::from_le_bytes(d[8 + o..16 + o].try_into().unwrap());
    assert_eq!(u32_at(&d, 32), 3);
    assert_eq!([u64_at(&d, 40), u64_at(&d, 56), u64_at(&d, 72)], [10, 30, 20]);
    assert_eq!([u32_at(&d, 48), u32_at(&d, 64), u32_at(&d, 80)], [1, 2, 3]);
    assert_eq!(d[8 + 52], 1);
    assert_eq!(u32_at(&d, 104), 1);
    assert_eq!(&d[8 + 108..8 + 140], user.as_ref());
    assert_eq!([u64_at(&d, 240), u64_at(&d, 256)], [30, 10]);
    // swap_remove(0): the last order takes its place.
    send(&mut s, metas(), arg(1, 0)).unwrap_or_else(|(e, l)| panic!("{e} {l:#?}"));
    let d = s.svm.get_account(&book).unwrap().data;
    assert_eq!(u32_at(&d, 32), 2);
    assert_eq!([u64_at(&d, 40), u64_at(&d, 56)], [20, 30]);
    let fails = |s: &mut Setup, data: Vec<u8>, why: &str| {
        let (_, logs) = send(s, metas(), data).expect_err(why);
        assert!(logs.iter().any(|l| l.contains(why)), "{why}: {logs:#?}");
    };
    fails(&mut s, arg(2, 2), "index out of bounds");
    fails(&mut s, arg(1, 2), "index out of bounds");
    send(&mut s, metas(), place(1, 1)).unwrap();
    send(&mut s, metas(), place(2, 2)).unwrap();
    fails(&mut s, place(3, 3), "the `List` is full");
    // A stored length past the capacity: every use stops.
    let mut acc = s.svm.get_account(&book).unwrap();
    acc.data[8 + 32..8 + 36].copy_from_slice(&5u32.to_le_bytes());
    s.svm.set_account(book, acc).unwrap();
    for data in [arg(2, 0), arg(1, 0), place(4, 4)] {
        fails(&mut s, data, "a `List`'s length is past its capacity");
    }
}
