//! `rattle-svm profile`: a profile of a run in Solana's VM adds up to the
//! compute units the VM reported, from the trace alone.

use litesvm::LiteSVM;
use solana_account::Account;
use solana_address::Address;
use solana_instruction::{AccountMeta, Instruction};
use solana_keypair::Keypair;
use solana_message::Message;
use solana_signer::Signer;
use solana_transaction::Transaction;

struct Run {
    svm: LiteSVM,
    id: Address,
    payer: Keypair,
    dir: std::path::PathBuf,
    root: String,
    src: String,
    out: rattle_svm::codegen::Output,
}

impl Run {
    fn new(dir: &std::path::Path, example: &str) -> Run {
        let root = format!("{}/../examples/{example}.rt", env!("CARGO_MANIFEST_DIR"));
        let src = std::fs::read_to_string(&root).unwrap();
        let base = std::path::Path::new(&root).parent().unwrap().to_path_buf();
        let mut read = |n: &str| std::fs::read_to_string(base.join(n)).or_else(|_| std::fs::read_to_string(n)).ok();
        let out = rattle_svm::compile_files(&root, &src, &mut read, rattle_svm::Options::default()).unwrap();
        let mut svm = LiteSVM::new_debuggable(true).with_mainnet_features();
        let id = Address::new_unique();
        svm.add_program(id, &rattle_svm::elf::write(&out)).unwrap();
        let payer = Keypair::new();
        svm.airdrop(&payer.pubkey(), 100_000_000_000).unwrap();
        Run { svm, id, payer, dir: dir.to_path_buf(), root, src, out }
    }

    fn account(&mut self, data: Vec<u8>) -> Address {
        let key = Address::new_unique();
        let lamports = self.svm.minimum_balance_for_rent_exemption(data.len());
        self.svm.set_account(key, Account { lamports, data, owner: self.id, executable: false, rent_epoch: 0 }).unwrap();
        key
    }

    /// Calls the program; checks that its trace's profile adds up to the
    /// units the VM reported, with and without being told them. Returns
    /// the profile's text.
    fn call(&mut self, data: Vec<u8>, accounts: Vec<AccountMeta>) -> String {
        for e in std::fs::read_dir(&self.dir).unwrap() {
            std::fs::remove_file(e.unwrap().path()).unwrap();
        }
        let ix = Instruction { program_id: self.id, accounts, data };
        self.svm.expire_blockhash();
        let tx = Transaction::new(&[&self.payer], Message::new(&[ix], Some(&self.payer.pubkey())), self.svm.latest_blockhash());
        let cu = match self.svm.send_transaction(tx) {
            Ok(m) => m.compute_units_consumed,
            Err(e) => e.meta.compute_units_consumed,
        };
        let regs: Vec<_> = std::fs::read_dir(&self.dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "regs"))
            .collect();
        assert_eq!(regs.len(), 1, "one invocation, one trace");
        let trace = rattle_svm::profile::parse_regs(&std::fs::read(&regs[0]).unwrap()).unwrap();
        // From the trace alone: the cost model is exact for these programs.
        let p = rattle_svm::profile::profile(&self.out, &trace, None).unwrap();
        assert_eq!(p.total, cu, "{}: the profile's total from the trace alone", self.root);
        assert!(!p.estimated);
        let base = std::path::Path::new(&self.root).parent().unwrap().to_path_buf();
        let mut read = |n: &str| std::fs::read_to_string(base.join(n)).or_else(|_| std::fs::read_to_string(n)).ok();
        let (text, total) =
            rattle_svm::profile_files(&self.root, &self.src, &mut read, rattle_svm::Options::default(), &trace, Some(cu), 10, std::env::var("RATTLE_PROFILE_ASM").is_ok()).unwrap();
        if std::env::var("RATTLE_PROFILE_ASM").is_ok() {
            std::fs::write(std::env::temp_dir().join(format!("rattle-{cu}.profile")), &text).unwrap();
        }
        assert_eq!(total, cu);
        text
    }
}

#[test]
fn profiles_add_up_to_the_vms_units() {
    let dir = std::env::temp_dir().join(format!("rattle-trace-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // litesvm writes each invocation's trace here.
    std::env::set_var("SBF_TRACE_DIR", &dir);

    let mut r = Run::new(&dir, "hello");
    let text = r.call(vec![], vec![]);
    assert!(text.contains("hello.rt:"), "{text}");

    let mut r = Run::new(&dir, "counter");
    let c = r.account(5u64.to_le_bytes().to_vec());
    let text = r.call(vec![], vec![AccountMeta::new(c, false)]);
    assert!(text.contains("Top "), "{text}");

    let mut r = Run::new(&dir, "amm");
    let pool = r.account(vec![0; 24]);
    let data = |w: [u64; 3]| w.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
    r.call(data([0, 1_000_000_000_000, 5_000_000_000_000]), vec![AccountMeta::new(pool, false)]);
    let mut s = 7u64;
    for k in 0..20 {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        r.call(data([1 + k % 2, 1 + (s >> 33) % 1_000_000_000, 0]), vec![AccountMeta::new(pool, false)]);
    }
    let text = r.call(data([1, 123_456_789, 0]), vec![AccountMeta::new(pool, false)]);
    assert!(text.contains("(runtime helpers)") && text.contains("amm.rt:109"), "{text}");
    // A failing call too: its units are profiled up to the failure.
    let text = r.call(data([1, 0, 0]), vec![AccountMeta::new(pool, false)]);
    assert!(text.contains("amm.rt"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}
