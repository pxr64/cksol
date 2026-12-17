use candid::{Decode, Encode, Principal};
use cksol_types::{
    DepositSolStatus, DepositSplStatus, MinterInfo, TxFinalizedStatus, WithdrawSolStatus,
    WithdrawSolStatusArgs, WithdrawSplStatus, WithdrawSplStatusArgs,
};
use cksol_types_internal::{
    MinterArg,
    event::{GetEventsArgs, GetEventsResult},
};
use ic_http_types::{HttpRequest, HttpResponse};
use pocket_ic::PocketIcBuilder;
use std::{env, fs, time::Instant};

const ROUNDS: u64 = 555;
const EVENT_COUNT: u64 = 10_000;

fn read_wasm(variable: &str) -> Vec<u8> {
    let path = env::var_os(variable).unwrap_or_else(|| panic!("Set {variable} to the minter Wasm"));
    fs::read(&path).unwrap_or_else(|error| panic!("Could not read {variable} at {path:?}: {error}"))
}

#[test]
#[ignore = "requires benchmark fixture Wasm and normal minter Wasm"]
fn should_replay_10k_mixed_events_on_upgrade() {
    let fixture_wasm = read_wasm("CKSOL_REPLAY_FIXTURE_WASM_PATH");
    let minter_wasm = read_wasm("CKSOL_MINTER_WASM_PATH");
    let pic = PocketIcBuilder::new().with_fiduciary_subnet().build();
    let controller = Principal::from_slice(&[42, 1]);
    let canister_id = pic.create_canister_with_settings(Some(controller), None);
    pic.add_cycles(canister_id, 20_000_000_000_000);
    pic.install_canister(
        canister_id,
        fixture_wasm,
        Encode!().unwrap(),
        Some(controller),
    );

    assert!(
        pic.update_call(
            canister_id,
            Principal::anonymous(),
            "seed_mixed_replay_batch",
            Encode!().unwrap(),
        )
        .is_err(),
        "only the controller may build the synthetic log"
    );
    let mut seeded_events = 0;
    while seeded_events < EVENT_COUNT {
        let reply = pic
            .update_call(
                canister_id,
                controller,
                "seed_mixed_replay_batch",
                Encode!().unwrap(),
            )
            .expect("seed a batch of SOL and SPL events");
        let event_count = Decode!(&reply, u64).unwrap();
        assert!(event_count > seeded_events && event_count <= EVENT_COUNT);
        seeded_events = event_count;
    }

    let query = |method, args| {
        pic.query_call(canister_id, controller, method, args)
            .unwrap_or_else(|error| panic!("{method}: {error:?}"))
    };
    let update = |method, args| {
        pic.update_call(canister_id, controller, method, args)
            .unwrap_or_else(|error| panic!("{method}: {error:?}"))
    };
    let minter_info =
        || Decode!(&query("get_minter_info", Encode!().unwrap()), MinterInfo).unwrap();
    let before = minter_info();

    let start = Instant::now();
    pic.upgrade_canister(
        canister_id,
        minter_wasm,
        Encode!(&Option::<MinterArg>::None).unwrap(),
        Some(controller),
    )
    .expect("the minter should upgrade and replay all 10,000 events");
    let upgrade_time = start.elapsed();

    assert_eq!(minter_info(), before);
    let reply = query(
        "get_events",
        Encode!(&GetEventsArgs {
            start: 0,
            length: 0
        })
        .unwrap(),
    );
    assert_eq!(
        Decode!(&reply, GetEventsResult).unwrap().total_event_count,
        EVENT_COUNT
    );

    let sol_deposit = query("deposit_sol_status", Encode!(&ROUNDS).unwrap());
    assert!(matches!(
        Decode!(&sol_deposit, DepositSolStatus).unwrap(),
        DepositSolStatus::Minted { .. }
    ));
    let spl_deposit = query("deposit_spl_status", Encode!(&(ROUNDS - 1)).unwrap());
    assert!(matches!(
        Decode!(&spl_deposit, DepositSplStatus).unwrap(),
        DepositSplStatus::Minted { .. }
    ));
    let sol_withdrawal = update(
        "withdraw_sol_status",
        Encode!(&WithdrawSolStatusArgs {
            block_index: ROUNDS * 3
        })
        .unwrap(),
    );
    assert!(matches!(
        Decode!(&sol_withdrawal, WithdrawSolStatus).unwrap(),
        WithdrawSolStatus::TxFinalized(TxFinalizedStatus::Success { .. })
    ));
    let spl_withdrawal = update(
        "withdraw_spl_status",
        Encode!(&WithdrawSplStatusArgs {
            cksol_burn_block_index: ROUNDS * 3 + 1
        })
        .unwrap(),
    );
    assert!(matches!(
        Decode!(&spl_withdrawal, WithdrawSplStatus).unwrap(),
        WithdrawSplStatus::TxFinalized {
            transaction: TxFinalizedStatus::Success { .. },
            ..
        }
    ));

    assert!(
        pic.update_call(
            canister_id,
            controller,
            "seed_mixed_replay_batch",
            Encode!().unwrap()
        )
        .is_err(),
        "the normal minter Wasm must not expose the fixture"
    );
    let metrics_request = HttpRequest {
        method: "GET".to_string(),
        url: "/metrics".to_string(),
        headers: vec![],
        body: Default::default(),
    };
    let reply = query("http_request", Encode!(&metrics_request).unwrap());
    let response = Decode!(&reply, HttpResponse).unwrap();
    assert_eq!(response.status_code, 200);
    let metrics = std::str::from_utf8(&response.body).unwrap();
    let instructions: u64 = metrics
        .lines()
        .find_map(|line| line.strip_prefix("post_upgrade_instructions_consumed "))
        .and_then(|sample| sample.split_whitespace().next())
        .expect("post_upgrade instruction metric")
        .parse()
        .unwrap();
    assert!(instructions > 0);
    println!(
        "Replayed {EVENT_COUNT} mixed events in {instructions} instructions ({} per event). PocketIC upgrade took {upgrade_time:?}.",
        instructions / EVENT_COUNT
    );
}
