//! The bonding curve in Solana's VM: a reference model, invariants over random
//! trading, and one test per attack the program must refuse.

use litesvm::LiteSVM;
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;
use std::str::FromStr;

const VSOL0: u64 = 30_000_000_000;
const VTOK0: u64 = 1_073_000_000_000_000;
const RTOK0: u64 = 793_100_000_000_000;
const SOL: u64 = 1_000_000_000;

fn program() -> Vec<u8> {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/bonding_curve.rt")).unwrap();
    rattle_svm::compile(&src).unwrap()
}

fn fee_on(a: u64) -> u64 {
    (a as u128 * 1).div_ceil(100) as u64
}

fn mul_div(a: u64, b: u64, c: u64) -> u64 {
    (a as u128 * b as u128 / c as u128) as u64
}

/// The curve's state, as the reference model and as read back from chain.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Curve {
    vsol: u64,
    vtok: u64,
    rsol: u64,
    rtok: u64,
    fees: u64,
}

impl Curve {
    fn new() -> Curve {
        Curve { vsol: VSOL0, vtok: VTOK0, rsol: 0, rtok: RTOK0, fees: 0 }
    }
    /// (tokens out, refund), or None if the program must refuse.
    fn buy(&mut self, sol_in: u64) -> Option<(u64, u64)> {
        if self.rtok == 0 || sol_in == 0 {
            return None;
        }
        let mut fee = fee_on(sol_in);
        let mut net = sol_in - fee;
        let mut out = mul_div(self.vtok, net, self.vsol + net);
        let mut refund = 0;
        if out >= self.rtok {
            out = self.rtok;
            net = mul_div(self.vsol, out, self.vtok - out) + 1;
            fee = fee_on(net);
            if net + fee > sol_in {
                return None;
            }
            refund = sol_in - net - fee;
        }
        if out == 0 {
            return None;
        }
        self.vsol += net;
        self.vtok -= out;
        self.rsol += net;
        self.rtok -= out;
        self.fees += fee;
        Some((out, refund))
    }
    fn sell(&mut self, tokens: u64) -> Option<u64> {
        if tokens == 0 {
            return None;
        }
        let gross = mul_div(self.vsol, tokens, self.vtok + tokens);
        if gross > self.rsol {
            return None;
        }
        let fee = fee_on(gross);
        let out = gross - fee;
        if out == 0 {
            return None;
        }
        self.vsol -= gross;
        self.vtok += tokens;
        self.rsol -= gross;
        self.rtok += tokens;
        self.fees += fee;
        Some(out)
    }
}

struct Env {
    svm: LiteSVM,
    id: Address,
}

struct User {
    kp: Keypair,
    position: Keypair,
}

fn system_program() -> Address {
    Address::from_str("11111111111111111111111111111111").unwrap()
}

fn transfer(from: &Address, to: &Address, lamports: u64) -> Instruction {
    let mut data = 2u32.to_le_bytes().to_vec();
    data.extend_from_slice(&lamports.to_le_bytes());
    Instruction { program_id: system_program(), accounts: vec![AccountMeta::new(*from, true), AccountMeta::new(*to, false)], data }
}

fn words(tag: u64, rest: &[u64]) -> Vec<u8> {
    let mut d = tag.to_le_bytes().to_vec();
    for w in rest {
        d.extend_from_slice(&w.to_le_bytes());
    }
    d
}

impl Env {
    fn new() -> Env {
        let mut svm = LiteSVM::new().with_mainnet_features();
        let id = Address::new_unique();
        svm.add_program(id, &program()).unwrap();
        Env { svm, id }
    }

    /// A zeroed account of `size` bytes owned by `owner`, rent exempt.
    fn blank(&mut self, key: &Address, size: usize, owner: Address) {
        let lamports = self.svm.minimum_balance_for_rent_exemption(size);
        self.svm.set_account(*key, Account { lamports, data: vec![0; size], owner, executable: false, rent_epoch: 0 }).unwrap();
    }

    fn user(&mut self) -> User {
        let kp = Keypair::new();
        self.svm.airdrop(&kp.pubkey(), 1_000 * SOL).unwrap();
        let position = Keypair::new();
        let id = self.id;
        self.blank(&position.pubkey(), 80, id);
        User { kp, position }
    }

    fn send(&mut self, ixs: &[Instruction], signers: &[&Keypair]) -> Result<Vec<String>, String> {
        self.svm.expire_blockhash();
        let tx = Transaction::new(signers, Message::new(ixs, Some(&signers[0].pubkey())), self.svm.latest_blockhash());
        self.svm.send_transaction(tx).map(|m| m.logs).map_err(|e| format!("{:?} {:#?}", e.err, e.meta.logs))
    }

    fn ix(&self, data: Vec<u8>, accounts: Vec<AccountMeta>) -> Instruction {
        Instruction { program_id: self.id, accounts, data }
    }

    fn create(&mut self, creator: &Keypair) -> Keypair {
        let curve = Keypair::new();
        let id = self.id;
        self.blank(&curve.pubkey(), 128, id);
        let mut data = 0u64.to_le_bytes().to_vec();
        data.extend_from_slice(&[b'R'; 32]);
        let ix = self.ix(data, vec![AccountMeta::new(curve.pubkey(), true), AccountMeta::new_readonly(creator.pubkey(), true)]);
        self.send(&[ix], &[creator, &curve]).unwrap();
        curve
    }

    fn open(&mut self, user: &User, curve: &Address) -> Result<Vec<String>, String> {
        let ix = self.ix(words(1, &[]), vec![
            AccountMeta::new(user.position.pubkey(), true),
            AccountMeta::new_readonly(*curve, false),
            AccountMeta::new_readonly(user.kp.pubkey(), true),
        ]);
        self.send(&[ix], &[&user.kp, &user.position])
    }

    fn buy(&mut self, user: &User, curve: &Address, sol_in: u64, min_out: u64) -> Result<Vec<String>, String> {
        let t = transfer(&user.kp.pubkey(), curve, sol_in);
        let ix = self.trade_ix(2, &[min_out], curve, &user.position.pubkey(), &user.kp.pubkey());
        self.send(&[t, ix], &[&user.kp])
    }

    fn sell(&mut self, user: &User, curve: &Address, tokens: u64, min_out: u64) -> Result<Vec<String>, String> {
        let ix = self.trade_ix(3, &[tokens, min_out], curve, &user.position.pubkey(), &user.kp.pubkey());
        self.send(&[ix], &[&user.kp])
    }

    fn trade_ix(&self, tag: u64, args: &[u64], curve: &Address, position: &Address, user: &Address) -> Instruction {
        self.ix(words(tag, args), vec![AccountMeta::new(*curve, false), AccountMeta::new(*position, false), AccountMeta::new(*user, true)])
    }

    fn curve(&self, key: &Address) -> (Curve, u64, u64) {
        let a = self.svm.get_account(key).unwrap();
        let w = |i: usize| u64::from_le_bytes(a.data[i..i + 8].try_into().unwrap());
        (Curve { vsol: w(8), vtok: w(16), rsol: w(24), rtok: w(32), fees: w(40) }, w(56), a.lamports)
    }

    fn balance(&self, position: &Address) -> u64 {
        let a = self.svm.get_account(position).unwrap();
        u64::from_le_bytes(a.data[8..16].try_into().unwrap())
    }

    fn lamports(&self, key: &Address) -> u64 {
        self.svm.get_account(key).map(|a| a.lamports).unwrap_or(0)
    }
}

fn code(r: Result<Vec<String>, String>) -> u32 {
    let e = r.expect_err("the program must refuse this");
    let at = e.find("Custom(").unwrap_or_else(|| panic!("not a program error: {e}"));
    e[at + 7..].split(')').next().unwrap().parse().unwrap()
}

/// The curve's books: its lamports are exactly rent + real SOL + fees.
fn assert_books(env: &Env, curve: &Address) {
    let (c, base, lamports) = env.curve(curve);
    assert_eq!(lamports, base + c.rsol + c.fees, "curve lamports drifted: {c:?}");
    assert!(c.vsol as u128 * c.vtok as u128 >= VSOL0 as u128 * VTOK0 as u128, "k fell below its start");
}

#[test]
fn random_trading_matches_the_model_and_keeps_the_books() {
    let mut env = Env::new();
    let creator = Keypair::new();
    env.svm.airdrop(&creator.pubkey(), SOL).unwrap();
    let curve = env.create(&creator).pubkey();
    let users: Vec<User> = (0..3).map(|_| env.user()).collect();
    for u in &users {
        env.open(u, &curve).unwrap();
    }
    let mut model = Curve::new();
    let mut held = [0u64; 3];
    let mut s: u64 = 7;
    for step in 0..150 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let i = (s % 3) as usize;
        let k_before = model.vsol as u128 * model.vtok as u128;
        if s % 5 < 3 || held[i] == 0 {
            let sol_in = 1 + (s >> 8) % (3 * SOL);
            let before = env.lamports(&users[i].kp.pubkey());
            match model.buy(sol_in) {
                Some((out, refund)) => {
                    env.buy(&users[i], &curve, sol_in, out).unwrap_or_else(|e| panic!("step {step}: {e}"));
                    held[i] += out;
                    let spent = before - env.lamports(&users[i].kp.pubkey());
                    assert_eq!(spent, sol_in - refund + 5000, "step {step}: buyer paid the wrong amount");
                }
                None => assert!(env.buy(&users[i], &curve, sol_in, 0).is_err()),
            }
        } else {
            let tokens = 1 + (s >> 8) % held[i];
            let before = env.lamports(&users[i].kp.pubkey());
            match model.sell(tokens) {
                Some(out) => {
                    env.sell(&users[i], &curve, tokens, out).unwrap_or_else(|e| panic!("step {step}: {e}"));
                    held[i] -= tokens;
                    assert_eq!(env.lamports(&users[i].kp.pubkey()), before + out - 5000, "step {step}: seller got the wrong amount");
                }
                None => assert!(env.sell(&users[i], &curve, tokens, 0).is_err()),
            }
        }
        assert!(model.vsol as u128 * model.vtok as u128 >= k_before, "step {step}: k fell");
        assert_eq!(env.curve(&curve).0, model, "step {step}");
        for (u, h) in users.iter().zip(held) {
            assert_eq!(env.balance(&u.position.pubkey()), h);
        }
        assert_eq!(held.iter().sum::<u64>(), RTOK0 - model.rtok, "tokens out of thin air");
        if step % 50 == 49 {
            println!("step {step}: {model:?} held {held:?}");
        }
        assert_books(&env, &curve);
    }
}

#[test]
fn a_round_trip_never_profits() {
    let mut env = Env::new();
    let creator = Keypair::new();
    env.svm.airdrop(&creator.pubkey(), SOL).unwrap();
    let curve = env.create(&creator).pubkey();
    let u = env.user();
    env.open(&u, &curve).unwrap();
    for sol_in in [1, 99, 100, 101, 12_345, SOL, 7 * SOL] {
        let before = env.lamports(&u.kp.pubkey());
        if env.buy(&u, &curve, sol_in, 0).is_err() {
            continue; // too small to buy a single token
        }
        let held = env.balance(&u.position.pubkey());
        let _ = env.sell(&u, &curve, held, 0);
        let after = env.lamports(&u.kp.pubkey());
        assert!(after + 10_000 <= before, "round trip of {sol_in} lamports gained {}", after as i128 - before as i128 + 10_000);
        assert_books(&env, &curve);
    }
}

#[test]
fn selling_out_refunds_the_excess_and_then_refuses_buys() {
    let mut env = Env::new();
    let creator = Keypair::new();
    env.svm.airdrop(&creator.pubkey(), SOL).unwrap();
    let curve = env.create(&creator).pubkey();
    let u = env.user();
    env.open(&u, &curve).unwrap();
    let mut model = Curve::new();
    let (out, refund) = model.buy(200 * SOL).unwrap();
    assert_eq!(out, RTOK0);
    assert!(refund > 0);
    let before = env.lamports(&u.kp.pubkey());
    env.buy(&u, &curve, 200 * SOL, RTOK0).unwrap();
    assert_eq!(before - env.lamports(&u.kp.pubkey()), 200 * SOL - refund + 5000);
    assert_eq!(env.curve(&curve).0, model);
    assert_books(&env, &curve);
    let v = env.user();
    env.open(&v, &curve).unwrap();
    assert_eq!(code(env.buy(&v, &curve, SOL, 0)), 14, "sold out");
    // Everyone can still sell, and the curve pays everyone out.
    env.sell(&u, &curve, RTOK0, 0).unwrap();
    let (c, base, lamports) = env.curve(&curve);
    assert_eq!(c.rtok, RTOK0);
    assert_eq!(lamports, base + c.rsol + c.fees);
}

#[test]
fn fees_go_only_to_the_creator() {
    let mut env = Env::new();
    let creator = Keypair::new();
    env.svm.airdrop(&creator.pubkey(), SOL).unwrap();
    let curve = env.create(&creator).pubkey();
    let u = env.user();
    env.open(&u, &curve).unwrap();
    env.buy(&u, &curve, 10 * SOL, 0).unwrap();
    let fees = env.curve(&curve).0.fees;
    assert_eq!(fees, SOL / 10);
    let id = env.id;
    let claim = |who: &Address| Instruction {
        program_id: id,
        accounts: vec![AccountMeta::new(curve, false), AccountMeta::new(*who, true)],
        data: words(4, &[]),
    };
    let ix = claim(&u.kp.pubkey());
    assert_eq!(code(env.send(&[ix], &[&u.kp])), 11, "a stranger claims the fees");
    let before = env.lamports(&creator.pubkey());
    let ix = claim(&creator.pubkey());
    env.send(&[ix], &[&creator]).unwrap();
    assert_eq!(env.lamports(&creator.pubkey()), before + fees - 5000);
    assert_eq!(env.curve(&curve).0.fees, 0);
    assert_books(&env, &curve);
}

#[test]
fn attacks_are_refused() {
    let mut env = Env::new();
    let creator = Keypair::new();
    env.svm.airdrop(&creator.pubkey(), 10 * SOL).unwrap();
    let curve_kp = env.create(&creator);
    let curve = curve_kp.pubkey();
    let other_curve = env.create(&creator).pubkey();
    let victim = env.user();
    let attacker = env.user();
    env.open(&victim, &curve).unwrap();
    env.open(&attacker, &curve).unwrap();
    env.buy(&victim, &curve, 5 * SOL, 0).unwrap();
    let victim_tokens = env.balance(&victim.position.pubkey());
    let snapshot = env.curve(&curve);

    // Sell the victim's tokens, signing as the attacker.
    let ix = env.trade_ix(3, &[victim_tokens, 0], &curve, &victim.position.pubkey(), &attacker.kp.pubkey());
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 11, "sell someone else's position");

    // Name the victim as seller without the victim's signature.
    let mut ix = env.trade_ix(3, &[victim_tokens, 0], &curve, &victim.position.pubkey(), &victim.kp.pubkey());
    ix.accounts[2].is_signer = false;
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 5, "sell without the owner's signature");

    // Use a position from one curve against another.
    assert_eq!(code(env.sell(&victim, &other_curve, 1, 0)), 10, "position from another curve");

    // A fake curve: same layout, generous numbers, owned by someone else.
    let fake = Address::new_unique();
    let mut data = vec![0u8; 128];
    data[..8].copy_from_slice(&0x4556_5255_4345_5452u64.to_le_bytes());
    data[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    data[16..24].copy_from_slice(&1u64.to_le_bytes());
    env.svm.set_account(fake, Account { lamports: 100 * SOL, data, owner: system_program(), executable: false, rent_epoch: 0 }).unwrap();
    assert_eq!(code(env.sell(&attacker, &fake, 1, 0)), 4, "curve not owned by the program");

    // Type confusion: a curve passed where a position goes.
    let ix = env.trade_ix(3, &[1, 0], &curve, &other_curve, &attacker.kp.pubkey());
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 9, "curve posing as a position");

    // The same account twice.
    let ix = env.trade_ix(3, &[1, 0], &curve, &curve, &attacker.kp.pubkey());
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 3, "duplicate accounts");

    // Initialize twice: reset a live curve, or take over a position.
    let mut data = 0u64.to_le_bytes().to_vec();
    data.extend_from_slice(&[0; 32]);
    let ix = env.ix(data, vec![AccountMeta::new(curve, true), AccountMeta::new_readonly(attacker.kp.pubkey(), true)]);
    assert_eq!(code(env.send(&[ix], &[&attacker.kp, &curve_kp])), 8, "re-create a curve");
    let ix = env.ix(words(1, &[]), vec![
        AccountMeta::new(victim.position.pubkey(), true),
        AccountMeta::new_readonly(curve, false),
        AccountMeta::new_readonly(attacker.kp.pubkey(), true),
    ]);
    assert_eq!(code(env.send(&[ix], &[&attacker.kp, &victim.position])), 8, "re-open a position");

    // Initialize someone else's blank account without its signature.
    let blank = Address::new_unique();
    let id = env.id;
    env.blank(&blank, 128, id);
    let mut data = 0u64.to_le_bytes().to_vec();
    data.extend_from_slice(&[0; 32]);
    let ix = env.ix(data, vec![AccountMeta::new(blank, false), AccountMeta::new_readonly(attacker.kp.pubkey(), true)]);
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 5, "create on an unsigned account");

    // Buy without paying.
    let ix = env.trade_ix(2, &[0], &curve, &attacker.position.pubkey(), &attacker.kp.pubkey());
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 12, "buy with no deposit");

    // Sell more than held, or u64::MAX.
    assert_eq!(code(env.sell(&attacker, &curve, 1, 0)), 15, "sell tokens not held");
    assert_eq!(code(env.sell(&victim, &curve, u64::MAX, 0)), 15, "sell u64::MAX");

    // Sell while SOL sits in the curve, to try to take it.
    let t = transfer(&attacker.kp.pubkey(), &curve, SOL);
    let ix = env.trade_ix(3, &[1, 0], &curve, &victim.position.pubkey(), &victim.kp.pubkey());
    assert_eq!(code(env.send(&[t, ix], &[&attacker.kp, &victim.kp])), 16, "sell with a pending deposit");

    // Slippage limits hold.
    assert_eq!(code(env.buy(&attacker, &curve, SOL, u64::MAX)), 13, "buy slippage");
    assert_eq!(code(env.sell(&victim, &curve, victim_tokens, u64::MAX)), 13, "sell slippage");

    // Wrong instruction data.
    let ix = env.ix(words(2, &[0, 0, 0]), vec![
        AccountMeta::new(curve, false),
        AccountMeta::new(attacker.position.pubkey(), false),
        AccountMeta::new(attacker.kp.pubkey(), true),
    ]);
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 7, "bad data length");
    let ix = env.ix(words(9, &[]), vec![AccountMeta::new(curve, false)]);
    assert_eq!(code(env.send(&[ix], &[&attacker.kp])), 1, "unknown instruction");

    // After all of it, nothing moved.
    assert_eq!(env.curve(&curve), snapshot, "an attack changed the curve");
    assert_eq!(env.balance(&victim.position.pubkey()), victim_tokens);
    assert_books(&env, &curve);
}
