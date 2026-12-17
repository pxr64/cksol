use crate::{
    address::{account_address, associated_token_address, minter_address},
    constants::{FEE_PER_SIGNATURE, RENT_EXEMPTION_THRESHOLD},
    lifecycle,
    numeric::{LedgerBurnIndex, LedgerMintIndex},
    rpc::BlockHeight,
    runtime::IcCanisterRuntime,
    sol_transfer::build_batch_withdrawal_message,
    state::{
        DepositBalance, DepositOrigin, QueuedDeposit, QueuedSplDeposit, SPL_SWEEP_TRANSACTION_FEE,
        SchnorrPublicKey, SplSweep, Sweep,
        audit::{process_event, replay_events},
        event::{
            CreditedDeposit, EventType, Signer, SplWithdrawalRequest, SplWithdrawalRequestTerms,
            TransactionPurpose, VersionedMessage, WithdrawalRequest,
        },
        init_once_state, mutate_state, read_state, reset_state,
    },
    storage::{reset_events, total_event_count, with_event_iter},
};
use canbench_rs::bench;
use candid::Principal;
use cksol_types_internal::{
    Ed25519KeyName, InitArgs, SolanaNetwork, SplTokenRegistration, UpgradeArgs,
};
use ic_ed25519::{PocketIcMasterPublicKeyId, PublicKey};
use icrc_ledger_types::icrc1::account::Account;
use solana_address::Address;
use solana_signature::Signature;

const INDEX_OFFSET_QUARANTINE: usize = 10_000;
const INDEX_OFFSET_WITHDRAWAL: usize = 20_000;
const INDEX_OFFSET_DROPPED: usize = 30_000;
const INDEX_OFFSET_EXPIRED: usize = 40_000;

fn init_args() -> InitArgs {
    InitArgs {
        sol_rpc_canister_id: Principal::from_slice(&[1_u8; 20]),
        ledger_canister_id: Principal::from_slice(&[2_u8; 20]),
        master_key_name: Ed25519KeyName::default(),
        minimum_withdrawal_amount: 10_000_000,
        minimum_deposit_amount: 10_000_000,
        withdrawal_fee: 5_000_000,
        deposit_sol_required_cycles: 1_000_000_000_000,
        solana_network: SolanaNetwork::Mainnet,
        deposit_sol_fee: 10_000_000_000,
        nonce_accounts: vec![nonce_account().to_string()],
        automatic_deposit_fee: Some(2_000_000),
    }
}

fn nonce_account() -> solana_address::Address {
    solana_address::Address::from([0x4E; 32])
}

fn nonce_value(i: usize) -> solana_hash::Hash {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&(i as u64).to_le_bytes());
    solana_hash::Hash::from(bytes)
}

fn signature(i: usize) -> Signature {
    let mut bytes = [0u8; 64];
    bytes[..8].copy_from_slice(&(i as u64).to_le_bytes());
    Signature::from(bytes)
}

fn principal(i: usize) -> Principal {
    let mut principal_bytes = [0u8; 29];
    principal_bytes[..8].copy_from_slice(&(i as u64).to_le_bytes());
    Principal::from_slice(&principal_bytes)
}

fn account(i: usize) -> Account {
    Account {
        owner: principal(i),
        subaccount: None,
    }
}

/// The master key the generator records, as the management canister returns it
/// under PocketIC, so the sweep destination matches the one the state derives.
fn master_key() -> SchnorrPublicKey {
    SchnorrPublicKey {
        public_key: PublicKey::pocketic_key(PocketIcMasterPublicKeyId::Key1),
        chain_code: [1; 32],
    }
}

fn nonce_withdrawal_message(
    nonce_value: solana_hash::Hash,
    destination: solana_address::Address,
    amount: u64,
) -> solana_message::Message {
    build_batch_withdrawal_message(
        &minter_address(&master_key()),
        &nonce_account(),
        nonce_value,
        &[(destination, amount)],
    )
    .expect("BUG: a single-transfer withdrawal message fits in a transaction")
}

fn record(event: EventType) {
    let runtime = IcCanisterRuntime::new();
    mutate_state(|s| process_event(s, event, &runtime));
}

fn queue_and_sweep(deposit_id: u64, account_index: usize, amount: u64, sig: Signature) {
    let account = account(account_index);
    let deposit = QueuedDeposit {
        account,
        address: deposit_address(account_index),
        balance: DepositBalance::new(amount + RENT_EXEMPTION_THRESHOLD)
            .expect("BUG: the balance covers the rent exemption threshold"),
        origin: DepositOrigin::Manual,
        deposit_fee: None,
    };
    record(EventType::QueuedDeposit {
        deposit_id,
        account,
        address: deposit.address,
        balance: deposit.balance,
        deposit_fee: None,
        origin: DepositOrigin::Manual,
    });
    let sweep = Sweep::plan([(deposit_id, deposit)], minter_address(&master_key()));
    record(EventType::SubmittedTransaction {
        signature: sig,
        message: VersionedMessage::Legacy(sweep.sweep_message(solana_message::Hash::default())),
        signers: vec![Signer::Account(account)],
        purpose: TransactionPurpose::SweepDeposit {
            deposit_ids: vec![deposit_id],
            block_height: BlockHeight::new(0),
        },
    });
}

fn deposit_address(account_index: usize) -> solana_address::Address {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&(account_index as u64).to_le_bytes());
    solana_address::Address::from(bytes)
}

fn accept_and_submit_withdrawal(account_index: usize, burn_index: u64, sig: Signature) {
    const WITHDRAWAL_FEE: u64 = 5_000_000;
    const WITHDRAWAL_AMOUNT: u64 = 10_000_000;
    const AMOUNT_TO_TRANSFER: u64 = WITHDRAWAL_AMOUNT - WITHDRAWAL_FEE;

    let destination = [0u8; 32];
    let burn_indices = vec![LedgerBurnIndex::from(burn_index)];
    record(EventType::AcceptedWithdrawalRequest(WithdrawalRequest {
        account: account(account_index),
        solana_address: destination,
        burn_block_index: LedgerBurnIndex::from(burn_index),
        burned_amount: WITHDRAWAL_AMOUNT,
        amount_to_transfer: AMOUNT_TO_TRANSFER,
    }));
    record(EventType::CreatedWithdrawalTransaction {
        burn_indices: burn_indices.clone(),
        nonce_account: nonce_account(),
        nonce_value: nonce_value(account_index),
    });
    record(EventType::SubmittedTransaction {
        signature: sig,
        message: VersionedMessage::Legacy(nonce_withdrawal_message(
            nonce_value(account_index),
            solana_address::Address::from(destination),
            AMOUNT_TO_TRANSFER,
        )),
        signers: vec![Signer::Minter],
        purpose: TransactionPurpose::Withdrawal { burn_indices },
    });
}

/// Populates the log with ~10k SOL events, then clears in-memory state so
/// that `replay_events` can rebuild it from stable storage.
fn setup_10k_events() {
    reset_events();
    reset_state();

    let runtime = IcCanisterRuntime::new();
    lifecycle::init(init_args(), runtime);

    // A sweep takes its destination from the recorded minter public key, so the
    // log starts with the event that records it.
    let master_key = master_key();
    record(EventType::MinterPublicKeyFetched {
        public_key: master_key.public_key,
        chain_code: master_key.chain_code,
    });

    const SWEEP_FEE: u64 = 5_000;
    let amount: u64 = 1_000_000_000;
    let mut next_deposit_id: u64 = 0;

    // Successful deposit cycles: queue → sweep → succeed → credit → mint
    // 1000 × 5 = 5000 events
    for i in 0..1000 {
        let deposit_id = next_deposit_id;
        next_deposit_id += 1;
        let sig = signature(i);

        queue_and_sweep(deposit_id, i, amount, sig);
        record(EventType::SucceededTransaction { signature: sig });
        record(EventType::CreditedSweep {
            signature: sig,
            amount_received: amount - SWEEP_FEE,
            mints: vec![CreditedDeposit {
                deposit_id,
                amount_to_mint: amount - SWEEP_FEE,
            }],
        });
        record(EventType::MintedSweptDeposit {
            deposit_id,
            mint_block_index: LedgerMintIndex::from(i as u64),
        });
    }

    // Quarantined sweeps: queue → sweep → succeed → quarantine
    // 200 × 4 = 800 events
    for i in 0..200 {
        let deposit_id = next_deposit_id;
        next_deposit_id += 1;
        let sig = signature(INDEX_OFFSET_QUARANTINE + i);

        queue_and_sweep(deposit_id, INDEX_OFFSET_QUARANTINE + i, amount, sig);
        record(EventType::SucceededTransaction { signature: sig });
        record(EventType::QuarantinedSweep { signature: sig });
    }

    // Withdrawal cycles: accept withdrawal → create transaction → submit → succeed
    // 500 × 4 = 2000 events
    for i in 0..500 {
        let sig = signature(INDEX_OFFSET_WITHDRAWAL + i);

        accept_and_submit_withdrawal(i, i as u64, sig);
        record(EventType::SucceededTransaction { signature: sig });
    }

    // Dropped sweeps: queue → sweep → fail
    // 500 × 3 = 1500 events
    for i in 0..500 {
        let deposit_id = next_deposit_id;
        next_deposit_id += 1;
        let sig = signature(INDEX_OFFSET_DROPPED + i);

        queue_and_sweep(deposit_id, INDEX_OFFSET_DROPPED + i, amount, sig);
        record(EventType::FailedTransaction { signature: sig });
    }

    // Expired sweeps: queue → sweep → expire
    // 300 × 3 = 900 events
    for i in 0..300 {
        let deposit_id = next_deposit_id;
        next_deposit_id += 1;
        let sig = signature(INDEX_OFFSET_EXPIRED + i);

        queue_and_sweep(deposit_id, INDEX_OFFSET_EXPIRED + i, amount, sig);
        record(EventType::ExpiredTransaction { signature: sig });
    }

    // Total: 1 (init) + 1 (minter public key) + 5000 + 800 + 2000 + 1500 + 900 = 10202 events
    assert_eq!(total_event_count(), 10202);
    reset_state();
}

/// Measures the number of instructions to replay ~10k events during post_upgrade.
#[bench(raw)]
fn post_upgrade_10k_events() -> canbench_rs::BenchResult {
    setup_10k_events();

    canbench_rs::bench_fn(|| {
        init_once_state(with_event_iter(|events| replay_events(events)));
    })
}

// Fixture generation and replay share the benchmark query's instruction budget.
const SPL_REPLAY_OPERATIONS: usize = 100;
const SPL_REPLAY_MINT: Address = Address::new_from_array([0xA5; 32]);
const SPL_REPLAY_TOKEN_AMOUNT: u64 = 10_000_000;
const SPL_REPLAY_DEPOSIT_FEE: u64 = 1_000;
const SPL_REPLAY_WITHDRAWAL_FEE: u64 = 2_000;

/// Initializes the minter, funds main and operating SOL through recorded events,
/// and registers one mint. This gives both cases the same ten-event prefix.
fn setup_spl_replay() {
    reset_events();
    reset_state();
    lifecycle::init(init_args(), IcCanisterRuntime::new());
    let key = master_key();
    record(EventType::MinterPublicKeyFetched {
        public_key: key.public_key,
        chain_code: key.chain_code,
    });

    let funding_signature = signature(SPL_REPLAY_OPERATIONS);
    let funding_amount = 10_000_000_000;
    let amount_received = funding_amount - FEE_PER_SIGNATURE;
    queue_and_sweep(0, 0, funding_amount, funding_signature);
    record(EventType::SucceededTransaction {
        signature: funding_signature,
    });
    record(EventType::CreditedSweep {
        signature: funding_signature,
        amount_received,
        mints: vec![CreditedDeposit {
            deposit_id: 0,
            amount_to_mint: amount_received,
        }],
    });
    record(EventType::MintedSweptDeposit {
        deposit_id: 0,
        mint_block_index: 0.into(),
    });
    record(EventType::RequestedOperatingRefill {
        refill_id: 0,
        amount: SPL_SWEEP_TRANSACTION_FEE * SPL_REPLAY_OPERATIONS as u64,
        created_at_time: 0,
    });
    record(EventType::CompletedOperatingRefill {
        refill_id: 0,
        burn_block_index: 1,
    });
    record(EventType::Upgrade(UpgradeArgs {
        add_spl_tokens: Some(vec![SplTokenRegistration {
            mint: SPL_REPLAY_MINT.to_string(),
            token_program: spl_token_interface::id().to_string(),
            decimals: 6,
            ledger_id: Principal::from_slice(&[3; 20]),
            symbol: "ckBench".to_string(),
            minimum_deposit_amount: 1,
            deposit_fee: SPL_REPLAY_DEPOSIT_FEE,
            deposits_paused: false,
            withdrawal_fee_token: Some(SPL_REPLAY_WITHDRAWAL_FEE),
        }]),
        ..Default::default()
    }));
    assert_eq!(total_event_count(), 10);
}

fn record_spl_deposit(index: usize, amount: u64) {
    let deposit_id = index as u64;
    let account = account(index);
    let key = master_key();
    let owner = account_address(&key, &account);
    let deposit = QueuedSplDeposit {
        account,
        mint: SPL_REPLAY_MINT,
        address: associated_token_address(&owner, &SPL_REPLAY_MINT),
        balance: amount + SPL_REPLAY_DEPOSIT_FEE,
        fee: SPL_REPLAY_DEPOSIT_FEE,
    };
    let sweep = read_state(|state| {
        let token = state.supported_spl_token(&deposit.mint).unwrap();
        SplSweep::plan(deposit_id, deposit.clone(), token, &key).unwrap()
    });
    let signature = signature(index);
    record(EventType::QueuedSplDeposit {
        deposit_id,
        account,
        mint: deposit.mint,
        address: deposit.address,
        balance: deposit.balance,
        fee: deposit.fee,
    });
    record(EventType::SubmittedTransaction {
        signature,
        message: sweep.sweep_message(solana_hash::Hash::default()).into(),
        signers: sweep.signers().to_vec(),
        purpose: TransactionPurpose::SweepSplDeposit {
            deposit_id,
            block_height: BlockHeight::new(0),
        },
    });
    record(EventType::SucceededTransaction { signature });
    record(EventType::CreditedSplSweep {
        signature,
        lamports_spent: SPL_SWEEP_TRANSACTION_FEE,
        deposit_id,
        amount_to_mint: deposit.amount_to_mint(),
    });
    record(EventType::MintedSweptSplDeposit {
        deposit_id,
        mint_block_index: deposit_id.into(),
    });
}

fn record_spl_withdrawal(index: usize) {
    let cksol_burn_block_index = LedgerBurnIndex::from(index as u64 + 2);
    let account = account(index);
    let terms = read_state(|state| {
        let token = state.supported_spl_token(&SPL_REPLAY_MINT).unwrap();
        SplWithdrawalRequestTerms {
            account,
            mint: token.mint,
            ledger_id: token.ledger_id,
            address: account_address(&master_key(), &account),
            amount: SPL_REPLAY_TOKEN_AMOUNT,
            token_fee: token.withdrawal_fee_token,
            fee: state.spl_withdrawal_fee(),
            rent_reserve: state.spl_withdrawal_rent_reserve(),
        }
    });
    let rent_spent = terms.rent_reserve;
    record(EventType::AcceptedSplWithdrawalRequest(
        SplWithdrawalRequest {
            terms,
            cksol_burn_block_index,
            ckspl_burn_block_index: LedgerBurnIndex::from(index as u64 + 1),
        },
    ));

    let nonce_account = nonce_account();
    record(EventType::CreatedSplWithdrawalTransaction {
        cksol_burn_block_index,
        nonce_account,
        nonce_value: nonce_value(index + 1),
    });
    let message = read_state(|state| {
        let created = &state.created_spl_withdrawal_txs()[&nonce_account];
        state
            .bound_spl_withdrawal_message(&nonce_account, created)
            .unwrap()
    });
    let signature = signature(index + SPL_REPLAY_OPERATIONS + 1);
    record(EventType::SubmittedTransaction {
        signature,
        message: message.into(),
        signers: vec![Signer::Minter],
        purpose: TransactionPurpose::SplWithdrawal {
            cksol_burn_block_index,
        },
    });
    // The destination ATA is created and uses the full rent reserve, so no refund is due.
    record(EventType::SucceededSplWithdrawalTransaction {
        signature,
        lamports_spent: FEE_PER_SIGNATURE + rent_spent,
        rent_spent,
    });
}

/// Measures 100 successful SPL deposits (five events each plus the funding prefix).
#[bench(raw)]
fn post_upgrade_100_spl_deposits() -> canbench_rs::BenchResult {
    setup_spl_replay();
    for index in 0..SPL_REPLAY_OPERATIONS {
        record_spl_deposit(index, SPL_REPLAY_TOKEN_AMOUNT);
    }
    assert_eq!(total_event_count(), 10 + 5 * SPL_REPLAY_OPERATIONS as u64);
    reset_state();

    let result = canbench_rs::bench_fn(|| {
        init_once_state(with_event_iter(|events| replay_events(events)));
    });
    read_state(|state| assert_eq!(state.spl_deposits().minted().len(), SPL_REPLAY_OPERATIONS));
    result
}

/// Measures 100 successful SPL withdrawals (four events each plus funding and one seed deposit).
#[bench(raw)]
fn post_upgrade_100_spl_withdrawals() -> canbench_rs::BenchResult {
    setup_spl_replay();
    record_spl_deposit(0, SPL_REPLAY_TOKEN_AMOUNT * SPL_REPLAY_OPERATIONS as u64);
    for index in 0..SPL_REPLAY_OPERATIONS {
        record_spl_withdrawal(index);
    }
    assert_eq!(total_event_count(), 15 + 4 * SPL_REPLAY_OPERATIONS as u64);
    reset_state();

    let result = canbench_rs::bench_fn(|| {
        init_once_state(with_event_iter(|events| replay_events(events)));
    });
    read_state(|state| {
        assert_eq!(
            state.successful_spl_withdrawal_requests().len(),
            SPL_REPLAY_OPERATIONS
        );
    });
    result
}
