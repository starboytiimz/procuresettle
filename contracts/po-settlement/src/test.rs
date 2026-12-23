use soroban_sdk::{
    contract, contractimpl, contracttype,
    testutils::{
        storage::Persistent as _, Address as _, Deployer as _, Events as _, IssuerFlags,
        Ledger as _, MockAuth, MockAuthInvoke,
    },
    token::{StellarAssetClient, TokenClient},
    Address, Env, IntoVal, InvokeError, Symbol, Vec,
};

use crate::{
    LineInput, PoError, PoSettlement, PoSettlementClient, PoStatus, PurchaseOrder, Receipt,
    ReceiptQuantityInput, ReceiptStatus, MAX_LINES, TTL_RENEW_THRESHOLD_LEDGERS,
    TTL_RENEW_TO_LEDGERS,
};

const CURRENT_NETWORK_MIN_PERSISTENT_TTL_LEDGERS: u32 = 2_073_600;
const CURRENT_NETWORK_MAX_TTL_LEDGERS: u32 = 3_110_400;

fn persistent_ttl(f: &Fixture, key: &crate::DataKey) -> u32 {
    f.env
        .as_contract(&f.contract, || f.env.storage().persistent().get_ttl(key))
}

// Stage 2A technical probe, intentionally test-only and outside the product API.
#[contract]
struct AtomicityProbe;

#[contracttype]
#[derive(Clone)]
enum ProbeKey {
    Marker,
}

#[contractimpl]
impl AtomicityProbe {
    pub fn settle(env: Env, token_address: Address, supplier: Address, amount: i128, marker: u32) {
        let contract = env.current_contract_address();
        env.storage().persistent().set(&ProbeKey::Marker, &marker);
        TokenClient::new(&env, &token_address).transfer(&contract, &supplier, &amount);
    }

    pub fn marker(env: Env) -> u32 {
        env.storage()
            .persistent()
            .get(&ProbeKey::Marker)
            .unwrap_or(0)
    }
}

struct Fixture {
    env: Env,
    contract: Address,
    buyer: Address,
    supplier: Address,
    token: Address,
}

fn fixture() -> Fixture {
    let env = Env::default();
    let buyer = Address::generate(&env);
    let supplier = Address::generate(&env);
    let issuer = Address::generate(&env);
    let token = env.register_stellar_asset_contract_v2(issuer).address();
    let contract = env.register(PoSettlement, ());
    Fixture {
        env,
        contract,
        buyer,
        supplier,
        token,
    }
}

fn fixture_with_current_network_ttl_params() -> (Fixture, u32) {
    let env = Env::default();
    let sdk_default_persistent_ttl = env.ledger().get().min_persistent_entry_ttl;
    env.ledger()
        .set_min_persistent_entry_ttl(CURRENT_NETWORK_MIN_PERSISTENT_TTL_LEDGERS);
    env.ledger()
        .set_max_entry_ttl(CURRENT_NETWORK_MAX_TTL_LEDGERS);
    let buyer = Address::generate(&env);
    let supplier = Address::generate(&env);
    let issuer = Address::generate(&env);
    let token = env.register_stellar_asset_contract_v2(issuer).address();
    let contract = env.register(PoSettlement, ());
    (
        Fixture {
            env,
            contract,
            buyer,
            supplier,
            token,
        },
        sdk_default_persistent_ttl,
    )
}

impl Fixture {
    fn client(&self) -> PoSettlementClient<'_> {
        PoSettlementClient::new(&self.env, &self.contract)
    }
}

fn valid_lines(env: &Env) -> Vec<LineInput> {
    soroban_sdk::vec![
        env,
        LineInput {
            line_id: 1,
            ordered_quantity: 10,
            unit_price: 6
        },
        LineInput {
            line_id: 2,
            ordered_quantity: 8,
            unit_price: 5
        },
    ]
}

fn authorized_create(f: &Fixture, po_id: u64, lines: &Vec<LineInput>) {
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "create_po",
        args: (
            po_id,
            f.buyer.clone(),
            f.supplier.clone(),
            f.token.clone(),
            lines.clone(),
        )
            .into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .create_po(&po_id, &f.buyer, &f.supplier, &f.token, lines);
}

fn authorized_accept(f: &Fixture, po_id: u64) {
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_po",
        args: (po_id,).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &invoke,
        }])
        .accept_po(&po_id);
}

fn header(f: &Fixture, po_id: u64) -> PurchaseOrder {
    f.client().get_po(&po_id)
}

fn create_and_accept(f: &Fixture, po_id: u64, lines: &Vec<LineInput>) {
    authorized_create(f, po_id, lines);
    authorized_accept(f, po_id);
}

fn token_balance(f: &Fixture, address: &Address) -> i128 {
    TokenClient::new(&f.env, &f.token).balance(address)
}

// Independent test oracle over public raw records. This intentionally does not
// call either production value calculation helper.
fn independently_calculate_receipt_value(f: &Fixture, po_id: u64, receipt_id: u64) -> i128 {
    let receipt = f.client().get_receipt(&po_id, &receipt_id);
    assert_eq!(receipt.line_count, receipt.line_ids.len());
    let mut expected = 0_i128;
    for line_id in receipt.line_ids.iter() {
        let delta = f.client().get_receipt_line(&po_id, &receipt_id, &line_id);
        assert_eq!(delta.line_id, line_id);
        let terms = f.client().get_line(&po_id, &line_id);
        expected = expected
            .checked_add(
                i128::from(delta.quantity_delta)
                    .checked_mul(terms.unit_price)
                    .expect("raw quantity × stored price fits"),
            )
            .expect("raw receipt total fits");
    }
    expected
}

fn independently_calculate_accepted_value(f: &Fixture, po_id: u64) -> i128 {
    let po = header(f, po_id);
    assert_eq!(po.line_count, po.line_ids.len());
    let mut expected = 0_i128;
    for line_id in po.line_ids.iter() {
        let line = f.client().get_line(&po_id, &line_id);
        expected = expected
            .checked_add(
                i128::from(line.accepted_quantity)
                    .checked_mul(line.unit_price)
                    .expect("raw accepted quantity × stored price fits"),
            )
            .expect("raw accepted total fits");
    }
    expected
}

#[test]
fn test_get_remaining_line_quantity_lifecycle() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let po_id = 100_u64;
    let receipt_id = 1_u64;

    // 1. Verify get_remaining_line_quantity returns Err(Ok(PoError::NotFound)) for non-existent PO before creation
    let res_missing_po = f.client().try_get_remaining_line_quantity(&po_id, &1);
    assert_eq!(res_missing_po, Err(Ok(PoError::NotFound)));

    // Create and fund PO
    authorized_create(&f, po_id, &lines);
    authorized_accept(&f, po_id);
    let po = header(&f, po_id);
    TokenClient::new(&f.env, &f.token).mint(&f.buyer, &po.total_value);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "fund_po",
        args: (po_id,).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .fund_po(&po_id);

    // - Full ordered_quantity immediately after PO creation and funding
    assert_eq!(f.client().get_remaining_line_quantity(&po_id, &1), 10);
    assert_eq!(f.client().get_remaining_line_quantity(&po_id, &2), 8);

    // - Unknown line_id on an existing PO returns Err(Ok(PoError::NotFound))
    let res_unknown_line = f.client().try_get_remaining_line_quantity(&po_id, &99);
    assert_eq!(res_unknown_line, Err(Ok(PoError::NotFound)));

    // Submit receipt with partial quantity for line 1 (e.g. 4 out of 10)
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4,
        },
    ];
    let submit_invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "submit_receipt",
        args: (po_id, receipt_id, quantities.clone()).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &submit_invoke,
        }])
        .submit_receipt(&po_id, &receipt_id, &quantities);

    // - Unchanged after a submitted (but not yet settled) receipt
    assert_eq!(f.client().get_remaining_line_quantity(&po_id, &1), 10);

    // Reject the receipt
    let reject_invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (po_id, receipt_id).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &reject_invoke,
        }])
        .reject_receipt(&po_id, &receipt_id);

    // - Unchanged after a rejected receipt
    assert_eq!(f.client().get_remaining_line_quantity(&po_id, &1), 10);

    // Submit new partial receipt and settle
    let receipt_id_2 = 2_u64;
    let quantities_2 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4,
        },
    ];
    let submit_invoke_2 = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "submit_receipt",
        args: (po_id, receipt_id_2, quantities_2.clone()).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &submit_invoke_2,
        }])
        .submit_receipt(&po_id, &receipt_id_2, &quantities_2);

    let settle_invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_receipt_and_settle",
        args: (po_id, receipt_id_2).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &settle_invoke,
        }])
        .accept_receipt_and_settle(&po_id, &receipt_id_2);

    // - Reduced remaining quantity after a partial receipt settlement (10 - 4 = 6)
    assert_eq!(f.client().get_remaining_line_quantity(&po_id, &1), 6);

    // Settle the rest of line 1 (6 remaining) and all of line 2 (8 remaining)
    let receipt_id_3 = 3_u64;
    let quantities_3 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    let submit_invoke_3 = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "submit_receipt",
        args: (po_id, receipt_id_3, quantities_3.clone()).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &submit_invoke_3,
        }])
        .submit_receipt(&po_id, &receipt_id_3, &quantities_3);

    let settle_invoke_3 = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_receipt_and_settle",
        args: (po_id, receipt_id_3).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &settle_invoke_3,
        }])
        .accept_receipt_and_settle(&po_id, &receipt_id_3);

    // - 0 once the line is fully accepted and the PO closes
    assert_eq!(f.client().get_remaining_line_quantity(&po_id, &1), 0);
    assert_eq!(f.client().get_remaining_line_quantity(&po_id, &2), 0);
    assert_eq!(header(&f, po_id).status, PoStatus::Closed);
}

fn create_funded_po(f: &Fixture, po_id: u64, lines: &Vec<LineInput>) {
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &1_000);
    create_and_accept(f, po_id, lines);
    f.client().mock_all_auths().fund_po(&po_id);
}

fn valid_receipt(f: &Fixture) -> Vec<ReceiptQuantityInput> {
    soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 4,
        },
    ]
}

fn authorized_submit(
    f: &Fixture,
    po_id: u64,
    receipt_id: u64,
    quantities: &Vec<ReceiptQuantityInput>,
) {
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "submit_receipt",
        args: (po_id, receipt_id, quantities.clone()).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &invoke,
        }])
        .submit_receipt(&po_id, &receipt_id, quantities);
}

fn authorized_settle(f: &Fixture, po_id: u64, receipt_id: u64) -> i128 {
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_receipt_and_settle",
        args: (po_id, receipt_id).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .accept_receipt_and_settle(&po_id, &receipt_id)
}

fn funded_flagship(f: &Fixture, po_id: u64) {
    let lines = valid_lines(&f.env);
    create_funded_po(f, po_id, &lines);
}

fn assert_settlement_unchanged(
    f: &Fixture,
    po_id: u64,
    receipt_id: u64,
    po_before: PurchaseOrder,
    balances_before: (i128, i128, i128),
) {
    assert_eq!(
        f.client().get_receipt(&po_id, &receipt_id).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(header(f, po_id), po_before);
    assert_eq!(f.client().get_line(&po_id, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&po_id, &2).accepted_quantity, 0);
    assert_eq!(
        (
            token_balance(f, &f.buyer),
            token_balance(f, &f.supplier),
            token_balance(f, &f.contract)
        ),
        balances_before
    );
}

fn authorized_cancel(f: &Fixture, po_id: u64) {
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "cancel_po",
        args: (po_id,).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[
            MockAuth {
                address: &f.buyer,
                invoke: &invoke,
            },
            MockAuth {
                address: &f.supplier,
                invoke: &invoke,
            },
        ])
        .cancel_po(&po_id);
}

fn assert_po_conservation(f: &Fixture, po_id: u64) {
    let po = header(f, po_id);
    let mut accepted_value = 0_i128;
    let mut i = 0;
    while i < po.line_count {
        let line_id = po.line_ids.get(i).unwrap();
        let line = f.client().get_line(&po_id, &line_id);
        accepted_value = accepted_value
            .checked_add(
                i128::from(line.accepted_quantity)
                    .checked_mul(line.unit_price)
                    .unwrap(),
            )
            .unwrap();
        i += 1;
    }
    assert_eq!(po.paid_value, accepted_value);

    if po.funded_value > 0 {
        let remaining = po
            .funded_value
            .checked_sub(po.paid_value)
            .unwrap()
            .checked_sub(po.refunded_value)
            .unwrap();
        assert!(remaining >= 0);
        assert_eq!(
            po.funded_value,
            po.paid_value
                .checked_add(po.refunded_value)
                .unwrap()
                .checked_add(remaining)
                .unwrap()
        );
        if po.status == PoStatus::Closed {
            assert_eq!(remaining, 0);
            assert_eq!(po.paid_value, po.total_value);
            assert_eq!(po.refunded_value, 0);
            for line_id in po.line_ids.iter() {
                let line = f.client().get_line(&po_id, &line_id);
                assert_eq!(line.accepted_quantity, line.ordered_quantity);
            }
        }
        if po.status == PoStatus::Cancelled {
            assert_eq!(remaining, 0);
            assert_eq!(
                po.funded_value,
                po.paid_value.checked_add(po.refunded_value).unwrap()
            );
        }
    }
}

#[test]
fn create_po_emits_po_created_with_expected_topics_and_data() {
    let f = fixture();
    let po_id = 40u64;
    let lines = valid_lines(&f.env);
    authorized_create(&f, po_id, &lines);

    let topics = soroban_sdk::vec![
        &f.env,
        Symbol::new(&f.env, "po_created").into_val(&f.env),
        po_id.into_val(&f.env),
    ];
    let data = (f.buyer.clone(), f.supplier.clone(), 100_i128).into_val(&f.env);
    assert_eq!(
        f.env.events().all(),
        soroban_sdk::vec![&f.env, (f.contract.clone(), topics, data)],
    );

    assert_eq!(
        f.client()
            .mock_all_auths()
            .try_create_po(&po_id, &f.buyer, &f.supplier, &f.token, &lines),
        Err(Ok(crate::PoError::AlreadyExists)),
    );
    assert!(f.env.events().all().events().is_empty());
}

#[test]
fn valid_po_creation_derives_total_and_stores_terms() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 41, &lines);

    let po = header(&f, 41);
    assert_eq!(po.po_id, 41);
    assert_eq!(po.buyer, f.buyer);
    assert_eq!(po.supplier, f.supplier);
    assert_eq!(po.token, f.token);
    assert_eq!(po.status, PoStatus::Draft);
    assert_eq!(po.total_value, 100);
    assert_eq!(po.line_count, 2);
    assert_eq!(f.client().get_line(&41, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&41, &1).ordered_quantity, 10);
    assert_eq!(f.client().get_line(&41, &1).unit_price, 6);
    assert_eq!(f.client().get_line(&41, &2).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&41, &2).ordered_quantity, 8);
    assert_eq!(f.client().get_line(&41, &2).unit_price, 5);
}

#[test]
fn get_line_accepted_quantity_tracks_settlement_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 235);
    assert_eq!(f.client().get_line_accepted_quantity(&235, &1), 0);
    assert_eq!(f.client().get_line_accepted_quantity(&235, &2), 0);

    let partial = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 5,
        },
    ];
    authorized_submit(&f, 235, 1, &partial);
    authorized_settle(&f, 235, 1);
    assert_eq!(f.client().get_line_accepted_quantity(&235, &1), 5);

    let final_receipt = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 5,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 235, 2, &final_receipt);
    authorized_settle(&f, 235, 2);
    assert_eq!(f.client().get_line_accepted_quantity(&235, &1), 10);
    assert_eq!(f.client().get_line_accepted_quantity(&235, &2), 8);
    assert_eq!(
        f.client().try_get_line_accepted_quantity(&999, &1),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_line_accepted_quantity(&235, &999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn po_metadata_getters_return_stored_values() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 42, &lines);

    assert_eq!(f.client().get_po_line_count(&42), 2);
    assert_eq!(f.client().get_po_buyer(&42), f.buyer);
    assert_eq!(f.client().get_po_supplier(&42), f.supplier);
    assert_eq!(f.client().get_po_token(&42), f.token);
    assert_eq!(f.client().get_po_total_value(&42), 100);
}

#[test]
fn get_line_unit_price_returns_stored_values_and_not_found() {
    let f = fixture();
    authorized_create(&f, 44, &valid_lines(&f.env));

    assert_eq!(f.client().get_line_unit_price(&44, &1), 6);
    assert_eq!(f.client().get_line_unit_price(&44, &2), 5);
    assert_eq!(
        f.client().try_get_line_unit_price(&999, &1),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_line_unit_price(&44, &999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn po_total_value_matches_independent_line_item_sum() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 3,
            ordered_quantity: 7,
            unit_price: 11,
        },
        LineInput {
            line_id: 5,
            ordered_quantity: 4,
            unit_price: 13,
        },
    ];
    authorized_create(&f, 43, &lines);

    let independent_sum = i128::from(7) * 11 + i128::from(4) * 13;
    assert_eq!(independent_sum, 129);
    assert_eq!(f.client().get_po_total_value(&43), independent_sum);
}

#[test]
fn po_total_value_returns_not_found_for_unknown_po() {
    let f = fixture();

    assert_eq!(
        f.client().try_get_po_total_value(&999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn po_metadata_getters_return_not_found_for_unknown_ids() {
    let f = fixture();

    assert_eq!(
        f.client().try_get_po_line_count(&999),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_po_buyer(&999),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_po_supplier(&999),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_po_token(&999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn get_receipt_unknown_po_returns_not_found() {
    let f = fixture();

    assert_eq!(
        f.client().try_get_receipt(&8888, &1),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn po_error_discriminant_stability() {
    assert_eq!(PoError::AlreadyExists as u32, 1);
    assert_eq!(PoError::NotFound as u32, 2);
    assert_eq!(PoError::InvalidPoId as u32, 3);
    assert_eq!(PoError::InvalidLine as u32, 4);
    assert_eq!(PoError::DuplicateLineId as u32, 5);
    assert_eq!(PoError::TooManyLines as u32, 6);
    assert_eq!(PoError::ArithmeticOverflow as u32, 7);
    assert_eq!(PoError::InvalidParties as u32, 8);
    assert_eq!(PoError::InvalidState as u32, 9);
    assert_eq!(PoError::ReceiptAlreadyExists as u32, 10);
    assert_eq!(PoError::InvalidReceipt as u32, 11);
    assert_eq!(PoError::DuplicateReceiptLine as u32, 12);
    assert_eq!(PoError::UnknownPoLine as u32, 13);
    assert_eq!(PoError::QuantityExceedsRemaining as u32, 14);
    assert_eq!(PoError::InvalidReceiptState as u32, 15);
    assert_eq!(PoError::ReceiptNotFound as u32, 16);
    assert_eq!(PoError::SettlementExceedsFunded as u32, 17);
}

#[test]
fn ttl_policy_covers_full_lifecycle_beyond_default_boundary_and_rebumps() {
    let (f, sdk_default_persistent_ttl) = fixture_with_current_network_ttl_params();
    let lines = valid_lines(&f.env);
    let default_persistent_ttl = f.env.ledger().get().min_persistent_entry_ttl;
    assert_eq!(sdk_default_persistent_ttl, 4_096);
    assert_eq!(
        default_persistent_ttl,
        CURRENT_NETWORK_MIN_PERSISTENT_TTL_LEDGERS
    );

    StellarAssetClient::new(&f.env, &f.token)
        .mock_all_auths()
        .mint(&f.buyer, &1_000);

    authorized_create(&f, 801, &lines);
    let header_key = crate::DataKey::Header(801);
    let line_a_key = crate::DataKey::Line(801, 1);
    let line_b_key = crate::DataKey::Line(801, 2);
    assert!(persistent_ttl(&f, &header_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &line_a_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &line_b_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(f.env.deployer().get_contract_instance_ttl(&f.contract) >= TTL_RENEW_TO_LEDGERS);
    assert!(f.env.deployer().get_contract_code_ttl(&f.contract) >= TTL_RENEW_TO_LEDGERS);

    authorized_accept(&f, 801);
    f.client().mock_all_auths().fund_po(&801);
    let r1 = valid_receipt(&f);
    authorized_submit(&f, 801, 1, &r1);
    let receipt_key = crate::DataKey::Receipt(801, 1);
    let receipt_line_a_key = crate::DataKey::ReceiptLine(801, 1, 1);
    let receipt_line_b_key = crate::DataKey::ReceiptLine(801, 1, 2);
    for key in [&receipt_key, &receipt_line_a_key, &receipt_line_b_key] {
        assert!(persistent_ttl(&f, key) >= TTL_RENEW_TO_LEDGERS);
    }

    // The SDK host defaults to 4,096 ledgers. Configure its current-network
    // persistent minimum (120 days), move beyond that unextended boundary, then
    // continue the real funded receipt settlement while the explicit 150-day
    // policy keeps every required entry live.
    let old_sequence = f.env.ledger().sequence();
    f.env
        .ledger()
        .set_sequence_number(old_sequence + default_persistent_ttl + 1);
    for key in [
        &header_key,
        &line_a_key,
        &line_b_key,
        &receipt_key,
        &receipt_line_a_key,
        &receipt_line_b_key,
    ] {
        assert!(persistent_ttl(&f, key) > 0);
    }
    assert_eq!(authorized_settle(&f, 801, 1), 56);
    assert_eq!(header(&f, 801).paid_value, 56);
    assert_eq!(
        f.client().get_receipt(&801, &1).status,
        ReceiptStatus::Settled
    );
    for key in [
        &header_key,
        &line_a_key,
        &line_b_key,
        &receipt_key,
        &receipt_line_a_key,
        &receipt_line_b_key,
    ] {
        assert!(persistent_ttl(&f, key) > default_persistent_ttl);
    }

    // Advance the PO records to just below the renewal threshold. Submitting
    // the next live receipt must re-bump the header and every PO line, including
    // a line not otherwise touched by a partial receipt.
    let line_ttl = persistent_ttl(&f, &line_a_key);
    assert!(line_ttl > TTL_RENEW_THRESHOLD_LEDGERS);
    let ledgers_to_threshold = line_ttl - TTL_RENEW_THRESHOLD_LEDGERS + 1;
    f.env
        .ledger()
        .set_sequence_number(f.env.ledger().sequence() + ledgers_to_threshold);
    let ttl_below_threshold = persistent_ttl(&f, &line_a_key);
    assert!(ttl_below_threshold < TTL_RENEW_THRESHOLD_LEDGERS);

    let final_receipt = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 4,
        },
    ];
    authorized_submit(&f, 801, 2, &final_receipt);
    assert!(persistent_ttl(&f, &header_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &line_a_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &line_b_key) >= TTL_RENEW_TO_LEDGERS);
    let final_receipt_key = crate::DataKey::Receipt(801, 2);
    let final_receipt_line_a_key = crate::DataKey::ReceiptLine(801, 2, 1);
    let final_receipt_line_b_key = crate::DataKey::ReceiptLine(801, 2, 2);
    for key in [
        &final_receipt_key,
        &final_receipt_line_a_key,
        &final_receipt_line_b_key,
    ] {
        assert!(persistent_ttl(&f, key) >= TTL_RENEW_TO_LEDGERS);
    }

    assert_eq!(authorized_settle(&f, 801, 2), 44);
    assert_eq!(header(&f, 801).status, PoStatus::Closed);
    assert_eq!(header(&f, 801).paid_value, 100);
    assert_eq!(header(&f, 801).refunded_value, 0);
    assert_eq!(
        f.client().get_receipt(&801, &2).status,
        ReceiptStatus::Settled
    );
    assert!(persistent_ttl(&f, &header_key) > 0);
    assert_po_conservation(&f, 801);
}

#[test]
fn ttl_getters_do_not_renew_business_records_but_active_write_does() {
    let (f, _) = fixture_with_current_network_ttl_params();
    funded_flagship(&f, 802);
    let receipt_lines = valid_receipt(&f);
    authorized_submit(&f, 802, 1, &receipt_lines);

    let header_key = crate::DataKey::Header(802);
    let line_a_key = crate::DataKey::Line(802, 1);
    let line_b_key = crate::DataKey::Line(802, 2);
    let receipt_key = crate::DataKey::Receipt(802, 1);
    let receipt_line_a_key = crate::DataKey::ReceiptLine(802, 1, 1);
    let receipt_line_b_key = crate::DataKey::ReceiptLine(802, 1, 2);
    let advance = TTL_RENEW_TO_LEDGERS - TTL_RENEW_THRESHOLD_LEDGERS / 2;
    f.env
        .ledger()
        .set_sequence_number(f.env.ledger().sequence() + advance);
    let before_header_ttl = persistent_ttl(&f, &header_key);
    let before_line_a_ttl = persistent_ttl(&f, &line_a_key);
    let before_line_b_ttl = persistent_ttl(&f, &line_b_key);
    let before_receipt_ttl = persistent_ttl(&f, &receipt_key);
    let before_receipt_line_a_ttl = persistent_ttl(&f, &receipt_line_a_key);
    let before_receipt_line_b_ttl = persistent_ttl(&f, &receipt_line_b_key);
    assert!(before_header_ttl < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(before_line_a_ttl < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(before_line_b_ttl < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(before_receipt_ttl < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(before_receipt_line_a_ttl < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(before_receipt_line_b_ttl < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(f.env.deployer().get_contract_instance_ttl(&f.contract) < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(f.env.deployer().get_contract_code_ttl(&f.contract) < TTL_RENEW_THRESHOLD_LEDGERS);

    assert_eq!(f.client().get_po(&802).po_id, 802);
    assert!(f.env.deployer().get_contract_instance_ttl(&f.contract) >= TTL_RENEW_TO_LEDGERS);
    assert!(f.env.deployer().get_contract_code_ttl(&f.contract) >= TTL_RENEW_TO_LEDGERS);
    assert_eq!(f.client().get_line(&802, &1).ordered_quantity, 10);
    assert_eq!(f.client().get_receipt(&802, &1).receipt_id, 1);
    assert_eq!(f.client().get_receipt_line(&802, &1, &1).quantity_delta, 6);
    assert_eq!(f.client().receipt_value(&802, &1), 56);
    assert_eq!(persistent_ttl(&f, &header_key), before_header_ttl);
    assert_eq!(persistent_ttl(&f, &line_a_key), before_line_a_ttl);
    assert_eq!(persistent_ttl(&f, &line_b_key), before_line_b_ttl);
    assert_eq!(persistent_ttl(&f, &receipt_key), before_receipt_ttl);
    assert_eq!(
        persistent_ttl(&f, &receipt_line_a_key),
        before_receipt_line_a_ttl
    );
    assert_eq!(
        persistent_ttl(&f, &receipt_line_b_key),
        before_receipt_line_b_ttl
    );

    assert_eq!(authorized_settle(&f, 802, 1), 56);
    assert!(persistent_ttl(&f, &header_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &line_a_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &line_b_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &receipt_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &receipt_line_a_key) >= TTL_RENEW_TO_LEDGERS);
    assert!(persistent_ttl(&f, &receipt_line_b_key) >= TTL_RENEW_TO_LEDGERS);
}

#[test]
fn supplier_acceptance_changes_only_status_and_second_acceptance_fails() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 42, &lines);
    let before = header(&f, 42);
    let line_a = f.client().get_line(&42, &1);
    let line_b = f.client().get_line(&42, &2);

    authorized_accept(&f, 42);

    let after = header(&f, 42);
    assert_eq!(after.status, PoStatus::Accepted);
    assert_eq!(after.po_id, before.po_id);
    assert_eq!(after.buyer, before.buyer);
    assert_eq!(after.supplier, before.supplier);
    assert_eq!(after.token, before.token);
    assert_eq!(after.total_value, before.total_value);
    assert_eq!(after.line_count, before.line_count);
    assert_eq!(f.client().get_line(&42, &1), line_a);
    assert_eq!(f.client().get_line(&42, &2), line_b);

    let result = f.client().try_accept_po(&42);
    assert!(result.is_err(), "second acceptance must fail");
    assert_eq!(header(&f, 42), after);
}

fn assert_accept_po_rejected_with_invalid_state(
    f: &Fixture,
    po_id: u64,
    expected_status: PoStatus,
) {
    let before = header(f, po_id);
    assert_eq!(before.status, expected_status);
    let result = f.client().try_accept_po(&po_id);
    assert_eq!(result, Err(Ok(PoError::InvalidState)));
    assert_eq!(header(f, po_id), before);
}

#[test]
fn accept_po_rejects_funded_po_with_invalid_state() {
    let f = fixture();
    funded_flagship(&f, 45);
    assert_accept_po_rejected_with_invalid_state(&f, 45, PoStatus::Funded);
}

#[test]
fn accept_po_rejects_closed_po_with_invalid_state() {
    let f = fixture();
    funded_flagship(&f, 46);
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 46, 1, &quantities);
    assert_eq!(authorized_settle(&f, 46, 1), 100);
    assert_accept_po_rejected_with_invalid_state(&f, 46, PoStatus::Closed);
}

#[test]
fn accept_po_rejects_cancelled_po_with_invalid_state() {
    let f = fixture();
    funded_flagship(&f, 47);
    authorized_cancel(&f, 47);
    assert_accept_po_rejected_with_invalid_state(&f, 47, PoStatus::Cancelled);
}

#[test]
fn accept_nonexistent_po_fails_with_not_found() {
    let f = fixture();
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_po",
        args: (9999_u64,).into_val(&f.env),
        sub_invokes: &[],
    };
    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &invoke,
        }])
        .try_accept_po(&9999);
    assert_eq!(result, Err(Ok(PoError::NotFound)));
}

#[test]
fn buyer_cannot_substitute_for_supplier_acceptance() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 43, &lines);
    let before = header(&f, 43);
    let wrong_actor = f.buyer.clone();
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_po",
        args: (43u64,).into_val(&f.env),
        sub_invokes: &[],
    };
    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &wrong_actor,
            invoke: &invoke,
        }])
        .try_accept_po(&43);
    assert!(result.is_err());
    assert_eq!(header(&f, 43), before);
}

#[test]
fn unauthorized_creation_leaves_no_po() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let result = f
        .client()
        .try_create_po(&44, &f.buyer, &f.supplier, &f.token, &lines);
    assert!(result.is_err());
    assert!(f.client().try_get_po(&44).is_err());
    assert!(f.client().try_get_line(&44, &1).is_err());
}

#[test]
fn zero_quantity_is_rejected_without_partial_state() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 4,
            unit_price: 2
        },
        LineInput {
            line_id: 2,
            ordered_quantity: 0,
            unit_price: 5
        },
    ];
    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&45, &f.buyer, &f.supplier, &f.token, &lines);
    assert!(result.is_err());
    assert!(f.client().try_get_po(&45).is_err());
    assert!(f.client().try_get_line(&45, &1).is_err());
}

#[test]
fn zero_price_is_rejected() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 1,
            unit_price: 0
        },
    ];
    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&46, &f.buyer, &f.supplier, &f.token, &lines);
    assert!(result.is_err());
    assert!(f.client().try_get_po(&46).is_err());
}

#[test]
fn negative_unit_price_is_rejected() {
    let f = fixture();
    let client = f.client();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 1,
            unit_price: -100,
        }
    ];
    let result =
        client
            .mock_all_auths()
            .try_create_po(&46, &f.buyer, &f.supplier, &f.token, &lines);

    assert_eq!(result, Err(Ok(PoError::InvalidLine)));
    assert_eq!(client.try_get_po(&46), Err(Ok(PoError::NotFound)));
    assert_eq!(client.try_get_line(&46, &1), Err(Ok(PoError::NotFound)));
}

#[test]
fn empty_line_collection_is_rejected() {
    let f = fixture();
    let lines = Vec::<LineInput>::new(&f.env);
    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&55, &f.buyer, &f.supplier, &f.token, &lines);
    assert!(result.is_err());
    assert!(f.client().try_get_po(&55).is_err());
}

#[test]
fn duplicate_adjacent_line_ids_return_exact_error_without_partial_state() {
    let f = fixture();

    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 4,
            unit_price: 2,
        },
        LineInput {
            line_id: 1,
            ordered_quantity: 2,
            unit_price: 7,
        },
    ];

    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&47, &f.buyer, &f.supplier, &f.token, &lines);

    assert_eq!(result, Err(Ok(PoError::DuplicateLineId)));

    assert_eq!(f.client().try_get_po(&47), Err(Ok(PoError::NotFound)));
    assert_eq!(f.client().try_get_line(&47, &1), Err(Ok(PoError::NotFound)));

    assert!(
        f.env.events().all().events().is_empty(),
        "Duplicate line IDs must not emit creation events"
    );
}

#[test]
fn duplicate_non_adjacent_line_ids_return_exact_error_without_partial_state() {
    let f = fixture();

    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 4,
            unit_price: 2,
        },
        LineInput {
            line_id: 2,
            ordered_quantity: 3,
            unit_price: 5,
        },
        LineInput {
            line_id: 1,
            ordered_quantity: 2,
            unit_price: 7,
        },
    ];

    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&56, &f.buyer, &f.supplier, &f.token, &lines);

    assert_eq!(result, Err(Ok(PoError::DuplicateLineId)));

    assert_eq!(f.client().try_get_po(&56), Err(Ok(PoError::NotFound)));

    for line_id in [1_u32, 2_u32] {
        assert_eq!(
            f.client().try_get_line(&56, &line_id),
            Err(Ok(PoError::NotFound))
        );
    }

    assert!(
        f.env.events().all().events().is_empty(),
        "Non-adjacent duplicate line IDs must not emit creation events"
    );
}

#[test]
fn duplicate_po_id_does_not_overwrite_header_or_lines() {
    let f = fixture();
    let original_lines = valid_lines(&f.env);
    authorized_create(&f, 48, &original_lines);
    let before_header = header(&f, 48);
    let before_line_a = f.client().get_line(&48, &1);
    let before_line_b = f.client().get_line(&48, &2);
    let replacement = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 99,
            unit_price: 99
        },
    ];
    let result = f.client().mock_all_auths().try_create_po(
        &48,
        &f.buyer,
        &f.supplier,
        &f.token,
        &replacement,
    );
    assert!(result.is_err());
    assert_eq!(header(&f, 48), before_header);
    assert_eq!(f.client().get_line(&48, &1), before_line_a);
    assert_eq!(f.client().get_line(&48, &2), before_line_b);
}

#[test]
#[test]
fn multiplication_overflow_returns_exact_error_without_partial_state() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: u64::MAX,
            unit_price: i128::MAX,
        },
    ];

    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&49, &f.buyer, &f.supplier, &f.token, &lines);

    assert_eq!(result, Err(Ok(PoError::ArithmeticOverflow)));

    assert_eq!(f.client().try_get_po(&49), Err(Ok(PoError::NotFound)));
    assert_eq!(f.client().try_get_line(&49, &1), Err(Ok(PoError::NotFound)));

    assert!(
        f.env.events().all().events().is_empty(),
        "Failed PO creation must not emit events"
    );
}

#[test]
#[test]
fn aggregate_total_overflow_returns_exact_error_without_partial_state() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 1,
            unit_price: i128::MAX,
        },
        LineInput {
            line_id: 2,
            ordered_quantity: 1,
            unit_price: 1,
        },
    ];

    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&50, &f.buyer, &f.supplier, &f.token, &lines);

    assert_eq!(result, Err(Ok(PoError::ArithmeticOverflow)));

    assert_eq!(f.client().try_get_po(&50), Err(Ok(PoError::NotFound)));

    for line_id in [1_u32, 2_u32] {
        assert_eq!(
            f.client().try_get_line(&50, &line_id),
            Err(Ok(PoError::NotFound))
        );
    }

    assert!(
        f.env.events().all().events().is_empty(),
        "Failed PO creation must not emit events"
    );
}

#[test]
fn line_count_limit_is_enforced_at_and_above_boundary() {
    let f = fixture();
    let mut max_lines = Vec::new(&f.env);
    let mut i = 0;
    while i < MAX_LINES {
        max_lines.push_back(LineInput {
            line_id: i + 1,
            ordered_quantity: 1,
            unit_price: 1,
        });
        i += 1;
    }
    f.client()
        .mock_all_auths()
        .create_po(&51, &f.buyer, &f.supplier, &f.token, &max_lines);
    assert_eq!(header(&f, 51).line_count, MAX_LINES);
    assert_eq!(header(&f, 51).total_value, i128::from(MAX_LINES));

    max_lines.push_back(LineInput {
        line_id: MAX_LINES + 1,
        ordered_quantity: 1,
        unit_price: 1,
    });
    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&52, &f.buyer, &f.supplier, &f.token, &max_lines);
    assert!(result.is_err());
    assert!(f.client().try_get_po(&52).is_err());
    assert!(f.client().try_get_line(&52, &1).is_err());
}

fn generate_n_lines(env: &Env, n: u32) -> Vec<LineInput> {
    let mut lines = Vec::new(env);
    let mut i = 0;
    while i < n {
        lines.push_back(LineInput {
            line_id: i + 1,
            ordered_quantity: 10,
            unit_price: 5,
        });
        i += 1;
    }
    lines
}

#[test]
fn line_count_boundary_validation_7_8_9() {
    let f = fixture();

    // 7 lines: below MAX_LINES bound (8) -> succeeds
    let lines_7 = generate_n_lines(&f.env, 7);
    f.client()
        .mock_all_auths()
        .create_po(&701, &f.buyer, &f.supplier, &f.token, &lines_7);
    let po_7 = header(&f, 701);
    assert_eq!(
        po_7.line_count, 7,
        "PO with 7 lines should have line_count of 7"
    );
    assert_eq!(
        po_7.total_value,
        7 * 10 * 5,
        "PO with 7 lines should calculate correct total value"
    );

    // 8 lines: exact MAX_LINES boundary -> succeeds
    let lines_8 = generate_n_lines(&f.env, 8);
    f.client()
        .mock_all_auths()
        .create_po(&702, &f.buyer, &f.supplier, &f.token, &lines_8);
    let po_8 = header(&f, 702);
    assert_eq!(
        po_8.line_count, 8,
        "PO with 8 lines should have line_count of 8 (MAX_LINES)"
    );
    assert_eq!(
        po_8.total_value,
        8 * 10 * 5,
        "PO with 8 lines should calculate correct total value"
    );

    // 9 lines: above MAX_LINES boundary -> fails with PoError::TooManyLines
    let lines_9 = generate_n_lines(&f.env, 9);
    let result_9 =
        f.client()
            .mock_all_auths()
            .try_create_po(&703, &f.buyer, &f.supplier, &f.token, &lines_9);
    assert_eq!(
        result_9,
        Err(Ok(PoError::TooManyLines)),
        "PO with 9 lines must return PoError::TooManyLines"
    );
    assert!(
        f.client().try_get_po(&703).is_err(),
        "PO with 9 lines must not persist header"
    );
    assert!(
        f.client().try_get_line(&703, &1).is_err(),
        "PO with 9 lines must not persist line entries"
    );
}

#[test]
#[test]
fn buyer_cannot_be_its_own_supplier() {
    let f = fixture();
    let lines = valid_lines(&f.env);

    let result = f
        .client()
        .mock_all_auths()
        .try_create_po(&53, &f.buyer, &f.buyer, &f.token, &lines);

    assert_eq!(result, Err(Ok(PoError::InvalidParties)));

    assert_eq!(f.client().try_get_po(&53), Err(Ok(PoError::NotFound)));

    for line_id in [1_u32, 2_u32] {
        assert_eq!(
            f.client().try_get_line(&53, &line_id),
            Err(Ok(PoError::NotFound))
        );
    }

    assert!(
        f.env.events().all().events().is_empty(),
        "Invalid parties must not produce PO creation events"
    );
}

#[test]
fn zero_po_and_line_ids_are_rejected() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 0,
            ordered_quantity: 1,
            unit_price: 1
        },
    ];
    let line_result =
        f.client()
            .mock_all_auths()
            .try_create_po(&54, &f.buyer, &f.supplier, &f.token, &lines);
    assert!(line_result.is_err());
    assert!(f.client().try_get_po(&54).is_err());

    let valid = valid_lines(&f.env);
    let po_result =
        f.client()
            .mock_all_auths()
            .try_create_po(&0, &f.buyer, &f.supplier, &f.token, &valid);
    assert!(po_result.is_err());
    assert!(f.client().try_get_po(&0).is_err());
}

#[test]
fn po_id_zero_returns_invalid_po_id() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&0, &f.buyer, &f.supplier, &f.token, &lines);
    assert_eq!(result, Err(Ok(PoError::InvalidPoId)));
    assert!(f.client().try_get_po(&0).is_err());
}

#[test]
fn create_po_max_line_id() {
    let f = fixture();
    let po_id = 54;
    let max_line_id = u32::MAX;
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: max_line_id,
            ordered_quantity: 3,
            unit_price: 5,
        },
    ];

    authorized_create(&f, po_id, &lines);

    let po = header(&f, po_id);
    let line = f.client().get_line(&po_id, &max_line_id);
    assert_eq!(po.line_ids, soroban_sdk::vec![&f.env, max_line_id]);
    assert_eq!(line.line_id, max_line_id);
    assert_eq!(line.ordered_quantity, 3);
    assert_eq!(line.unit_price, 5);
}

#[test]
fn minimal_valid_po_creation() {
    let f = fixture();
    let po_id = 54;
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 1,
            unit_price: 1,
        },
    ];

    authorized_create(&f, po_id, &lines);

    let po = header(&f, po_id);
    assert_eq!(po.total_value, 1);
    assert_eq!(po.status, PoStatus::Draft);
}

#[test]
fn line_id_zero_returns_invalid_line() {
    let f = fixture();
    let po_id = 54;
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 10,
            unit_price: 6,
        },
        LineInput {
            line_id: 0,
            ordered_quantity: 5,
            unit_price: 10,
        },
    ];
    let result =
        f.client()
            .mock_all_auths()
            .try_create_po(&po_id, &f.buyer, &f.supplier, &f.token, &lines);
    assert_eq!(result, Err(Ok(PoError::InvalidLine)));
    assert!(f.client().try_get_po(&po_id).is_err());
    assert!(f.client().try_get_line(&po_id, &0).is_err());
    assert!(f.client().try_get_line(&po_id, &1).is_err());
}

#[test]
fn successful_funding_transfers_exact_stored_total_and_preserves_terms() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &500);
    // A pre-existing pooled balance is not attributed to this PO.
    admin.mock_all_auths().mint(&f.contract, &25);
    create_and_accept(&f, 60, &lines);
    let before_header = header(&f, 60);
    let before_a = f.client().get_line(&60, &1);
    let before_b = f.client().get_line(&60, &2);
    assert_eq!(before_header.funded_value, 0);
    assert_eq!(token_balance(&f, &f.buyer), 500);
    assert_eq!(token_balance(&f, &f.contract), 25);

    f.client().mock_all_auths().fund_po(&60);

    let after = header(&f, 60);
    assert_eq!(token_balance(&f, &f.buyer), 400);
    assert_eq!(token_balance(&f, &f.contract), 125);
    assert_eq!(after.status, PoStatus::Funded);
    assert_eq!(after.funded_value, 100);
    assert_eq!(after.total_value, 100);
    assert_eq!(after.po_id, before_header.po_id);
    assert_eq!(after.buyer, before_header.buyer);
    assert_eq!(after.supplier, before_header.supplier);
    assert_eq!(after.token, before_header.token);
    assert_eq!(after.line_count, before_header.line_count);
    assert_eq!(f.client().get_line(&60, &1), before_a);
    assert_eq!(f.client().get_line(&60, &2), before_b);
}

#[test]
fn funding_publishes_po_funded_event_with_buyer_and_total_value() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &500);
    create_and_accept(&f, 91, &lines);

    f.client().mock_all_auths().fund_po(&91);

    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "po_funded").into_val(&f.env),
                    91_u64.into_val(&f.env),
                ],
                (f.buyer.clone(), 100_i128).into_val(&f.env),
            ),
        ]
    );
}


#[test]
fn funding_before_acceptance_fails_without_moving_tokens_or_state() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let admin = StellarAssetClient::new(&f.env, &f.token);

    admin.mock_all_auths().mint(&f.buyer, &500);
    authorized_create(&f, 61, &lines);

    let po_before = header(&f, 61);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);
    let events_before = f.env.events().all();

    assert_eq!(
        f.client().mock_all_auths().try_fund_po(&61),
        Err(Ok(PoError::InvalidState))
    );

    assert_eq!(header(&f, 61), po_before);
    assert_eq!(header(&f, 61).status, PoStatus::Draft);
    assert_eq!(header(&f, 61).funded_value, 0);

    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);

    assert_eq!(f.env.events().all(), events_before);
}

#[test]
fn unauthorized_account_cannot_fund_po() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &500);
    create_and_accept(&f, 62, &lines);
    let before_po = header(&f, 62);
    assert_eq!(before_po.status, PoStatus::Accepted);
    let before_lines = (f.client().get_line(&62, &1), f.client().get_line(&62, &2));
    let before_supplier = token_balance(&f, &f.supplier);
    let before_buyer = token_balance(&f, &f.buyer);
    let before_contract = token_balance(&f, &f.contract);
    let wrong_actor = Address::generate(&f.env);
    let before_attacker = token_balance(&f, &wrong_actor);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "fund_po",
        args: (62u64,).into_val(&f.env),
        sub_invokes: &[],
    };

    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &wrong_actor,
            invoke: &invoke,
        }])
        .try_fund_po(&62);

    assert_eq!(result, Err(Err(InvokeError::Abort)));
    // The SDK's typed client collapses host errors into Abort. Check the
    // diagnostic event to distinguish missing authorization from other failures.
    assert!(f.env.host().get_events().unwrap().0.iter().any(|event| {
        use soroban_sdk::xdr::{ContractEventBody, ScError, ScVal};

        let ContractEventBody::V0(body) = &event.event.body;
        event.failed_call
            && body
                .topics
                .iter()
                .any(|topic| matches!(topic, ScVal::Error(ScError::Auth(_))))
    }));
    assert_eq!(header(&f, 62), before_po);
    assert_eq!(
        (f.client().get_line(&62, &1), f.client().get_line(&62, &2)),
        before_lines,
    );
    assert_eq!(token_balance(&f, &f.supplier), before_supplier);
    assert_eq!(token_balance(&f, &wrong_actor), before_attacker);
    assert_eq!(token_balance(&f, &f.buyer), before_buyer);
    assert_eq!(token_balance(&f, &f.contract), before_contract);
}

#[test]
fn insufficient_buyer_balance_cannot_leave_false_funded_state() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &99);
    create_and_accept(&f, 63, &lines);
    let before_buyer = token_balance(&f, &f.buyer);
    let before_contract = token_balance(&f, &f.contract);

    let result = f.client().mock_all_auths().try_fund_po(&63);

    assert!(
        result.is_err(),
        "SAC transfer must fail for insufficient balance"
    );
    let po = header(&f, 63);
    assert_eq!(po.status, PoStatus::Accepted);
    assert_eq!(po.funded_value, 0);
    assert_eq!(token_balance(&f, &f.buyer), before_buyer);
    assert_eq!(token_balance(&f, &f.contract), before_contract);
}


#[test]
fn duplicate_funding_cannot_charge_buyer_twice() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    let admin = StellarAssetClient::new(&f.env, &f.token);

    admin.mock_all_auths().mint(&f.buyer, &500);
    create_and_accept(&f, 64, &lines);

    f.client().mock_all_auths().fund_po(&64);

    let po_before = header(&f, 64);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);
    let events_before = f.env.events().all();

    assert_eq!(
        f.client().mock_all_auths().try_fund_po(&64),
        Err(Ok(PoError::InvalidState))
    );

    assert_eq!(header(&f, 64), po_before);
    assert_eq!(po_before.status, PoStatus::Funded);
    assert_eq!(po_before.funded_value, po_before.total_value);

    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);

    assert_eq!(f.env.events().all(), events_before);
}



#[test]
fn fund_cancelled_po_returns_invalid_state() {
    let f = fixture();
    let po_id = 64;
    create_and_accept(&f, po_id, &valid_lines(&f.env));
    authorized_cancel(&f, po_id);

    let cancelled = header(&f, po_id);
    assert_eq!(cancelled.status, PoStatus::Cancelled);
    let buyer_balance = cancelled.total_value;
    StellarAssetClient::new(&f.env, &f.token)
        .mock_all_auths()
        .mint(&f.buyer, &buyer_balance);
    let escrow_balance = token_balance(&f, &f.contract);

    let result = f.client().mock_all_auths().try_fund_po(&po_id);

    assert_eq!(result, Err(Ok(PoError::InvalidState)));
    assert_eq!(header(&f, po_id), cancelled);
    assert_eq!(token_balance(&f, &f.buyer), buyer_balance);
    assert_eq!(token_balance(&f, &f.contract), escrow_balance);
}

#[test]
fn unknown_po_funding_fails_without_token_changes() {
    let f = fixture();
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &500);
    let before_buyer = token_balance(&f, &f.buyer);
    let before_contract = token_balance(&f, &f.contract);

    assert!(f.client().mock_all_auths().try_fund_po(&999).is_err());

    assert_eq!(token_balance(&f, &f.buyer), before_buyer);
    assert_eq!(token_balance(&f, &f.contract), before_contract);
}

#[test]
fn multiple_pos_keep_funding_accounting_independent() {
    let f = fixture();
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &500);
    let x = valid_lines(&f.env);
    let y = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 3,
            unit_price: 7,
        },
    ];
    create_and_accept(&f, 65, &x);
    create_and_accept(&f, 66, &y);
    let before_contract = token_balance(&f, &f.contract);

    f.client().mock_all_auths().fund_po(&65);

    assert_eq!(header(&f, 65).status, PoStatus::Funded);
    assert_eq!(header(&f, 65).funded_value, 100);
    assert_eq!(header(&f, 66).status, PoStatus::Accepted);
    assert_eq!(header(&f, 66).funded_value, 0);
    assert_eq!(token_balance(&f, &f.contract), before_contract + 100);

    f.client().mock_all_auths().fund_po(&66);
    assert_eq!(header(&f, 65).funded_value, 100);
    assert_eq!(header(&f, 66).funded_value, 21);
    assert_eq!(header(&f, 66).status, PoStatus::Funded);
    assert_eq!(token_balance(&f, &f.contract), before_contract + 121);
}

#[test]
fn submit_receipt_nonexistent_po_returns_not_found() {
    let f = fixture();
    let quantities = valid_receipt(&f);

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&9999, &1, &quantities);

    assert_eq!(result, Err(Ok(PoError::NotFound)));
}

#[test]
fn valid_receipt_submission_only_records_supplier_assertion() {
    let f = fixture();
    funded_flagship(&f, 70);
    let quantities = valid_receipt(&f);
    let buyer_before = token_balance(&f, &f.buyer);
    let contract_before = token_balance(&f, &f.contract);
    let po_before = header(&f, 70);
    authorized_submit(&f, 70, 1, &quantities);

    let receipt = f.client().get_receipt(&70, &1);
    assert_eq!(receipt.status, ReceiptStatus::Submitted);
    assert_eq!(receipt.line_count, 2);
    assert_eq!(f.client().get_receipt_line(&70, &1, &1).quantity_delta, 6);
    assert_eq!(f.client().get_receipt_line(&70, &1, &2).quantity_delta, 4);
    assert_eq!(header(&f, 70), po_before);
    assert_eq!(header(&f, 70).status, PoStatus::Funded);
    assert_eq!(header(&f, 70).funded_value, 100);
    assert_eq!(f.client().get_line(&70, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&70, &2).accepted_quantity, 0);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
    assert_eq!(token_balance(&f, &f.supplier), 0);
}

#[test]
fn receipt_submission_publishes_receipt_submitted_event_with_supplier() {
    let f = fixture();
    funded_flagship(&f, 92);
    let quantities = valid_receipt(&f);

    authorized_submit(&f, 92, 1, &quantities);

    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "receipt_submitted").into_val(&f.env),
                    92_u64.into_val(&f.env),
                    1_u64.into_val(&f.env),
                ],
                f.supplier.clone().into_val(&f.env),
            ),
        ]
    );
}

#[test]
fn receipt_preflight_calculates_runtime_value_56() {
    let f = fixture();
    funded_flagship(&f, 71);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 71, 1, &quantities);

    assert_eq!(f.client().receipt_value(&71, &1), 56);
}

#[test]
fn non_supplier_cannot_submit_receipt() {
    let f = fixture();
    funded_flagship(&f, 72);
    let quantities = valid_receipt(&f);
    let po_before = header(&f, 72);
    let buyer_before = token_balance(&f, &f.buyer);
    let contract_before = token_balance(&f, &f.contract);
    let wrong_actor = Address::generate(&f.env);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "submit_receipt",
        args: (72u64, 1u64, quantities.clone()).into_val(&f.env),
        sub_invokes: &[],
    };

    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &wrong_actor,
            invoke: &invoke,
        }])
        .try_submit_receipt(&72, &1, &quantities);

    assert!(result.is_err());
    assert!(f.client().try_get_receipt(&72, &1).is_err());
    assert_eq!(header(&f, 72), po_before);
    assert_eq!(f.client().get_line(&72, &1).accepted_quantity, 0);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
}

#[test]
fn receipt_submission_before_funding_is_rejected() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    create_and_accept(&f, 73, &lines);
    let quantities = valid_receipt(&f);

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&73, &1, &quantities);

    assert!(result.is_err());
    assert!(f.client().try_get_receipt(&73, &1).is_err());
    assert_eq!(header(&f, 73).status, PoStatus::Accepted);
}

#[test]
fn duplicate_receipt_id_preserves_original_receipt() {
    let f = fixture();
    funded_flagship(&f, 74);
    let original = valid_receipt(&f);
    authorized_submit(&f, 74, 1, &original);
    let before_header: Receipt = f.client().get_receipt(&74, &1);
    let before_a = f.client().get_receipt_line(&74, &1, &1);
    let before_b = f.client().get_receipt_line(&74, &1, &2);
    let replacement = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&74, &1, &replacement);

    assert!(result.is_err());
    assert_eq!(f.client().get_receipt(&74, &1), before_header);
    assert_eq!(f.client().get_receipt_line(&74, &1, &1), before_a);
    assert_eq!(f.client().get_receipt_line(&74, &1, &2), before_b);
}

#[test]
fn receipt_ids_are_scoped_per_po() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    create_funded_po(&f, 75, &lines);
    create_funded_po(&f, 76, &lines);
    let quantities = valid_receipt(&f);

    authorized_submit(&f, 75, 1, &quantities);
    authorized_submit(&f, 76, 1, &quantities);

    assert_eq!(f.client().get_receipt(&75, &1).po_id, 75);
    assert_eq!(f.client().get_receipt(&76, &1).po_id, 76);
}

#[test]
fn empty_receipt_quantities_vector_is_rejected() {
    let f = fixture();
    funded_flagship(&f, 77);
    let quantities = Vec::<ReceiptQuantityInput>::new(&f.env);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "submit_receipt",
        args: (77_u64, 1_u64, quantities.clone()).into_val(&f.env),
        sub_invokes: &[],
    };
    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &invoke,
        }])
        .try_submit_receipt(&77, &1, &quantities);

    assert_eq!(result, Err(Ok(PoError::InvalidReceipt)));
    assert_eq!(
        f.client().try_get_receipt(&77, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}

#[test]
fn zero_receipt_id_is_rejected_and_receipt_lines_are_bounded_by_po() {
    let f = fixture();
    funded_flagship(&f, 90);
    let quantities = valid_receipt(&f);
    let zero_id = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&90, &0, &quantities);
    assert!(zero_id.is_err());
    assert!(f.client().try_get_receipt(&90, &0).is_err());

    let too_many = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 1,
        },
        ReceiptQuantityInput {
            line_id: 3,
            quantity_delta: 1,
        },
    ];
    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&90, &1, &too_many);
    assert!(result.is_err());
    assert!(f.client().try_get_receipt(&90, &1).is_err());
}

#[test]
fn zero_receipt_quantity_is_rejected_without_persistence() {
    let f = fixture();
    funded_flagship(&f, 78);
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 0,
        },
    ];

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&78, &1, &quantities);

    assert!(result.is_err());
    assert!(f.client().try_get_receipt(&78, &1).is_err());
}

#[test]
fn zero_line_id_is_rejected_without_persistence() {
    let f = fixture();
    funded_flagship(&f, 77);
    let po_before = header(&f, 77);
    let lines_before = (f.client().get_line(&77, &1), f.client().get_line(&77, &2));
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 0,
            quantity_delta: 1,
        },
    ];

    assert_eq!(
        f.client()
            .mock_all_auths()
            .try_submit_receipt(&77, &1, &quantities),
        Err(Ok(PoError::InvalidReceipt))
    );
    assert_eq!(
        f.client().try_get_receipt(&77, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(header(&f, 77), po_before);
    assert_eq!(f.client().get_line(&77, &1), lines_before.0);
    assert_eq!(f.client().get_line(&77, &2), lines_before.1);
}

#[test]
fn duplicate_line_in_receipt_is_rejected_without_partial_state() {
    let f = fixture();
    funded_flagship(&f, 79);
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 3,
        },
    ];

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&79, &1, &quantities);

    assert!(result.is_err());
    assert!(f.client().try_get_receipt(&79, &1).is_err());
    assert!(f.client().try_get_receipt_line(&79, &1, &1).is_err());
}


#[test]
fn unknown_po_line_is_rejected_without_receipt_state() {
    let f = fixture();
    funded_flagship(&f, 80);

    let po_before = header(&f, 80);
    let line_a_before = f.client().get_line(&80, &1);
    let line_b_before = f.client().get_line(&80, &2);
    let balances_before = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );
    let events_before = f.env.events().all();

    // Case 1: Receipt contains only an unknown PO line.
    let unknown_only = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 3,
            quantity_delta: 1,
        },
    ];

    let unknown_result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&80, &1, &unknown_only);

    assert_eq!(
        unknown_result,
        Err(Ok(PoError::UnknownPoLine))
    );

    assert_eq!(
        f.client().try_get_receipt(&80, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );

    // Case 2: A valid line followed by an unknown line.
    let mixed_quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1,
        },
        ReceiptQuantityInput {
            line_id: 3,
            quantity_delta: 1,
        },
    ];

    let mixed_result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&80, &2, &mixed_quantities);

    assert_eq!(
        mixed_result,
        Err(Ok(PoError::UnknownPoLine))
    );

    // Neither failed submission may persist a receipt header.
    for receipt_id in [1_u64, 2_u64] {
        assert_eq!(
            f.client().try_get_receipt(&80, &receipt_id),
            Err(Ok(PoError::ReceiptNotFound))
        );
    }

    // No receipt-line records may be partially persisted.
    for receipt_id in [1_u64, 2_u64] {
        for line_id in [1_u32, 3_u32] {
            assert_eq!(
                f.client()
                    .try_get_receipt_line(&80, &receipt_id, &line_id),
                Err(Ok(PoError::ReceiptNotFound))
            );
        }
    }

    // Existing purchase order and its lines remain unchanged.
    assert_eq!(header(&f, 80), po_before);
    assert_eq!(f.client().get_line(&80, &1), line_a_before);
    assert_eq!(f.client().get_line(&80, &2), line_b_before);

    // No token transfers or unintended contract events.
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract),
        ),
        balances_before
    );

    assert_eq!(f.env.events().all(), events_before);
}


#[test]
fn oversized_receipt_quantity_is_rejected_without_state_changes() {
    let f = fixture();
    funded_flagship(&f, 81);
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 11,
        },
    ];
    let po_before = header(&f, 81);
    let buyer_before = token_balance(&f, &f.buyer);
    let contract_before = token_balance(&f, &f.contract);

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&81, &1, &quantities);

    assert!(result.is_err());
    assert!(f.client().try_get_receipt(&81, &1).is_err());
    assert_eq!(header(&f, 81), po_before);
    assert_eq!(f.client().get_line(&81, &1).accepted_quantity, 0);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
}

#[test]
fn full_line_quantity_boundary_preflights_to_total_value() {
    let f = fixture();
    funded_flagship(&f, 82);
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 82, 1, &quantities);

    assert_eq!(f.client().receipt_value(&82, &1), 100);
    assert_eq!(f.client().get_line(&82, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&82, &2).accepted_quantity, 0);
    assert_eq!(header(&f, 82).funded_value, 100);
}

#[test]
fn buyer_rejection_only_changes_receipt_status() {
    let f = fixture();
    funded_flagship(&f, 83);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 83, 1, &quantities);
    let po_before = header(&f, 83);
    let line_a = f.client().get_line(&83, &1);
    let line_b = f.client().get_line(&83, &2);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);

    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (83u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .reject_receipt(&83, &1);

    assert_eq!(
        f.client().get_receipt(&83, &1).status,
        ReceiptStatus::Rejected
    );
    assert_eq!(header(&f, 83), po_before);
    assert_eq!(f.client().get_line(&83, &1), line_a);
    assert_eq!(f.client().get_line(&83, &2), line_b);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
}

#[test]
fn receipt_rejection_publishes_expected_topics_and_buyer_data() {
    let f = fixture();
    funded_flagship(&f, 216);
    authorized_submit(&f, 216, 1, &valid_receipt(&f));

    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (216u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .reject_receipt(&216, &1);

    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "receipt_rejected").into_val(&f.env),
                    216_u64.into_val(&f.env),
                    1_u64.into_val(&f.env),
                ],
                f.buyer.clone().into_val(&f.env),
            ),
        ]
    );
}

#[test]
fn receipt_value_for_rejected_receipt_fails() {
    let f = fixture();
    funded_flagship(&f, 88);
    authorized_submit(&f, 88, 1, &valid_receipt(&f));

    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (88_u64, 1_u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .reject_receipt(&88, &1);

    assert_eq!(
        f.client().try_receipt_value(&88, &1),
        Err(Ok(PoError::InvalidReceiptState))
    );
}

#[test]
fn unauthorized_rejection_leaves_receipt_and_po_unchanged() {
    let f = fixture();
    funded_flagship(&f, 84);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 84, 1, &quantities);
    let po_before = header(&f, 84);
    let wrong_actor = Address::generate(&f.env);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (84u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };

    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &wrong_actor,
            invoke: &invoke,
        }])
        .try_reject_receipt(&84, &1);

    assert!(result.is_err());
    assert_eq!(
        f.client().get_receipt(&84, &1).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(header(&f, 84), po_before);
    assert_eq!(f.client().get_line(&84, &1).accepted_quantity, 0);
}

#[test]
fn repeated_rejection_fails_without_changing_rejected_receipt() {
    let f = fixture();
    funded_flagship(&f, 85);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 85, 1, &quantities);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (85u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .reject_receipt(&85, &1);
    let rejected = f.client().get_receipt(&85, &1);

    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .try_reject_receipt(&85, &1);

    assert!(result.is_err());
    assert_eq!(f.client().get_receipt(&85, &1), rejected);
}

#[test]
fn rejected_receipt_id_remains_consumed() {
    let f = fixture();
    funded_flagship(&f, 86);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 86, 1, &quantities);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (86u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .reject_receipt(&86, &1);
    let rejected = f.client().get_receipt(&86, &1);
    let replacement = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1,
        },
    ];

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&86, &1, &replacement);

    assert!(result.is_err());
    assert_eq!(f.client().get_receipt(&86, &1), rejected);
}

#[test]
fn receipt_preflight_is_read_only() {
    let f = fixture();
    funded_flagship(&f, 87);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 87, 1, &quantities);
    let po_before = header(&f, 87);
    let line_a = f.client().get_line(&87, &1);
    let line_b = f.client().get_line(&87, &2);
    let receipt = f.client().get_receipt(&87, &1);
    let receipt_a = f.client().get_receipt_line(&87, &1, &1);
    let receipt_b = f.client().get_receipt_line(&87, &1, &2);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);

    assert_eq!(f.client().receipt_value(&87, &1), 56);

    assert_eq!(header(&f, 87), po_before);
    assert_eq!(f.client().get_line(&87, &1), line_a);
    assert_eq!(f.client().get_line(&87, &2), line_b);
    assert_eq!(f.client().get_receipt(&87, &1), receipt);
    assert_eq!(f.client().get_receipt_line(&87, &1, &1), receipt_a);
    assert_eq!(f.client().get_receipt_line(&87, &1, &2), receipt_b);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
}

#[test]
fn get_receipt_status_returns_submitted_rejected_and_settled() {
    let f = fixture();
    funded_flagship(&f, 211);
    let first = valid_receipt(&f);
    authorized_submit(&f, 211, 1, &first);
    assert_eq!(
        f.client().get_receipt_status(&211, &1),
        ReceiptStatus::Submitted
    );

    let reject = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (211u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &reject,
        }])
        .reject_receipt(&211, &1);
    assert_eq!(
        f.client().get_receipt_status(&211, &1),
        ReceiptStatus::Rejected
    );

    let second = valid_receipt(&f);
    authorized_submit(&f, 211, 2, &second);
    assert_eq!(authorized_settle(&f, 211, 2), 56);
    assert_eq!(
        f.client().get_receipt_status(&211, &2),
        ReceiptStatus::Settled
    );
    assert_eq!(
        f.client().get_receipt_status(&211, &1),
        ReceiptStatus::Rejected
    );
}

#[test]
fn receipt_value_on_settled_receipt_returns_historical_amount() {
    let f = fixture();
    let client = f.client();
    let po_id = 87;
    let receipt_id = 1;
    funded_flagship(&f, po_id);
    authorized_submit(&f, po_id, receipt_id, &valid_receipt(&f));
    assert_eq!(authorized_settle(&f, po_id, receipt_id), 56);
    assert_eq!(
        client.get_receipt(&po_id, &receipt_id).status,
        ReceiptStatus::Settled
    );

    let state = || {
        (
            client.get_po(&po_id),
            client.get_receipt(&po_id, &receipt_id),
            [1, 2].map(|id| {
                (
                    client.get_line(&po_id, &id),
                    client.get_receipt_line(&po_id, &receipt_id, &id),
                )
            }),
            [&f.buyer, &f.supplier, &f.contract].map(|address| token_balance(&f, address)),
        )
    };
    let before = state();
    assert_eq!(client.receipt_value(&po_id, &receipt_id), 56);
    assert_eq!(state(), before);
}

#[test]
fn preflight_accepts_maximum_reachable_po_value_without_overflow() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 1,
            unit_price: i128::MAX,
        },
    ];
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &i128::MAX);
    create_and_accept(&f, 88, &lines);
    f.client().mock_all_auths().fund_po(&88);
    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1,
        },
    ];
    authorized_submit(&f, 88, 1, &quantities);

    assert_eq!(f.client().receipt_value(&88, &1), i128::MAX);
}

#[test]
fn get_receipt_status_is_po_scoped_and_missing_receipts_error() {
    let f = fixture();
    funded_flagship(&f, 212);
    funded_flagship(&f, 213);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 212, 1, &quantities);

    assert_eq!(
        f.client().get_receipt_status(&212, &1),
        ReceiptStatus::Submitted
    );
    assert!(matches!(
        f.client().try_get_receipt_status(&212, &2),
        Err(Ok(PoError::ReceiptNotFound))
    ));
    assert!(matches!(
        f.client().try_get_receipt_status(&213, &1),
        Err(Ok(PoError::ReceiptNotFound))
    ));
}

#[test]
fn get_receipt_line_ids_tracks_submission_rejection_settlement_and_po_scope() {
    let f = fixture();
    funded_flagship(&f, 244);
    funded_flagship(&f, 245);

    let single = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];
    authorized_submit(&f, 244, 1, &single);
    assert_eq!(
        f.client().get_receipt_line_ids(&244, &1),
        soroban_sdk::vec![&f.env, 1]
    );

    let reject = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (244u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &reject,
        }])
        .reject_receipt(&244, &1);
    assert_eq!(
        f.client().get_receipt_line_ids(&244, &1),
        soroban_sdk::vec![&f.env, 1]
    );

    let multi = valid_receipt(&f);
    authorized_submit(&f, 244, 2, &multi);
    assert_eq!(
        f.client().get_receipt_line_ids(&244, &2),
        soroban_sdk::vec![&f.env, 1, 2]
    );
    authorized_settle(&f, 244, 2);
    assert_eq!(
        f.client().get_receipt_status(&244, &2),
        ReceiptStatus::Settled
    );
    assert_eq!(
        f.client().get_receipt_line_ids(&244, &2),
        soroban_sdk::vec![&f.env, 1, 2]
    );

    assert_eq!(
        f.client().try_get_receipt_line_ids(&244, &999),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        f.client().try_get_receipt_line_ids(&245, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}

#[test]
fn submitted_receipts_do_not_reserve_quantities_and_preflight_is_current_state_only() {
    let f = fixture();
    funded_flagship(&f, 89);
    let receipt_a = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6,
        },
    ];
    let receipt_b = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4,
        },
    ];
    authorized_submit(&f, 89, 1, &receipt_a);
    authorized_submit(&f, 89, 2, &receipt_b);

    assert_eq!(f.client().receipt_value(&89, &1), 36);
    assert_eq!(f.client().receipt_value(&89, &2), 24);
    assert_eq!(f.client().get_line(&89, &1).accepted_quantity, 0);
    assert_eq!(header(&f, 89).funded_value, 100);
    assert_eq!(header(&f, 89).status, PoStatus::Funded);
}

#[test]
fn flagship_partial_and_final_receipts_settle_quantity_derived_values() {
    let f = fixture();
    funded_flagship(&f, 90);
    let initial_buyer = token_balance(&f, &f.buyer);
    let initial_supplier = token_balance(&f, &f.supplier);
    let initial_contract = token_balance(&f, &f.contract);
    let po_before = header(&f, 90);
    assert_eq!(po_before.total_value, 100);
    assert_eq!(po_before.funded_value, 100);
    assert_eq!(po_before.paid_value, 0);
    assert_eq!(po_before.refunded_value, 0);
    let line_a_terms = f.client().get_line(&90, &1);
    let line_b_terms = f.client().get_line(&90, &2);
    assert_eq!(line_a_terms.ordered_quantity, 10);
    assert_eq!(line_a_terms.unit_price, 6);
    assert_eq!(line_b_terms.ordered_quantity, 8);
    assert_eq!(line_b_terms.unit_price, 5);

    let r1 = valid_receipt(&f);
    authorized_submit(&f, 90, 1, &r1);
    let r1_record = f.client().get_receipt(&90, &1);
    assert_eq!(r1_record.status, ReceiptStatus::Submitted);
    assert_eq!(r1_record.line_count, 2);
    let r1_a = f.client().get_receipt_line(&90, &1, &1);
    let r1_b = f.client().get_receipt_line(&90, &1, &2);
    assert_eq!(r1_a.quantity_delta, 6);
    assert_eq!(r1_b.quantity_delta, 4);
    let expected_r1 = independently_calculate_receipt_value(&f, 90, 1);
    assert_eq!(expected_r1, (6_i128 * 6) + (4_i128 * 5));
    assert_eq!(expected_r1, 56);

    assert_eq!(authorized_settle(&f, 90, 1), expected_r1);
    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "receipt_settled").into_val(&f.env),
                    90_u64.into_val(&f.env),
                    1_u64.into_val(&f.env),
                ],
                expected_r1.into_val(&f.env),
            ),
        ]
    );
    assert_eq!(
        f.client().get_receipt(&90, &1).status,
        ReceiptStatus::Settled
    );
    assert_eq!(f.client().get_line(&90, &1).accepted_quantity, 6);
    assert_eq!(f.client().get_line(&90, &2).accepted_quantity, 4);
    let after_r1 = header(&f, 90);
    assert_eq!(after_r1.status, PoStatus::Funded);
    assert_eq!(after_r1.paid_value, expected_r1);
    assert_eq!(after_r1.funded_value, 100);
    assert_eq!(after_r1.refunded_value, 0);
    assert_eq!(
        independently_calculate_accepted_value(&f, 90),
        after_r1.paid_value
    );
    assert_eq!(token_balance(&f, &f.buyer), initial_buyer);
    assert_eq!(
        token_balance(&f, &f.supplier),
        initial_supplier + expected_r1
    );
    assert_eq!(
        token_balance(&f, &f.contract),
        initial_contract - expected_r1
    );

    let r2 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 4
        },
    ];
    authorized_submit(&f, 90, 2, &r2);
    let r2_record = f.client().get_receipt(&90, &2);
    assert_eq!(r2_record.status, ReceiptStatus::Submitted);
    assert_eq!(r2_record.line_count, 2);
    assert_eq!(f.client().get_receipt_line(&90, &2, &1).quantity_delta, 4);
    assert_eq!(f.client().get_receipt_line(&90, &2, &2).quantity_delta, 4);
    let expected_r2 = independently_calculate_receipt_value(&f, 90, 2);
    assert_eq!(expected_r2, (4_i128 * 6) + (4_i128 * 5));
    assert_eq!(expected_r2, 44);

    assert_eq!(authorized_settle(&f, 90, 2), expected_r2);
    assert_eq!(
        f.client().get_receipt(&90, &2).status,
        ReceiptStatus::Settled
    );
    assert_eq!(f.client().get_line(&90, &1).accepted_quantity, 10);
    assert_eq!(f.client().get_line(&90, &2).accepted_quantity, 8);
    let final_po = header(&f, 90);
    assert_eq!(final_po.status, PoStatus::Closed);
    assert_eq!(final_po.total_value, 100);
    assert_eq!(final_po.funded_value, 100);
    assert_eq!(final_po.paid_value, expected_r1 + expected_r2);
    assert_eq!(final_po.paid_value, 100);
    assert_eq!(final_po.refunded_value, 0);
    assert_eq!(independently_calculate_accepted_value(&f, 90), 100);
    assert_eq!(token_balance(&f, &f.buyer), initial_buyer);
    assert_eq!(
        token_balance(&f, &f.supplier),
        initial_supplier + expected_r1 + expected_r2
    );
    assert_eq!(
        token_balance(&f, &f.contract),
        initial_contract - expected_r1 - expected_r2
    );
}

#[test]
fn final_settlement_also_publishes_po_closed_event() {
    let f = fixture();
    funded_flagship(&f, 230);
    let full_receipt = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 230, 1, &full_receipt);
    authorized_settle(&f, 230, 1);

    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "receipt_settled").into_val(&f.env),
                    230_u64.into_val(&f.env),
                    1_u64.into_val(&f.env),
                ],
                100_i128.into_val(&f.env),
            ),
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "po_closed").into_val(&f.env),
                    230_u64.into_val(&f.env),
                ],
                (f.buyer.clone(), f.supplier.clone(), 100_i128).into_val(&f.env),
            ),
        ]
    );
}

#[test]
fn only_recorded_buyer_can_settle_and_rejected_receipt_cannot_settle() {
    let f = fixture();
    funded_flagship(&f, 91);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 91, 1, &quantities);
    let po_before = header(&f, 91);
    let lines_before = (f.client().get_line(&91, &1), f.client().get_line(&91, &2));
    let balances_before = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_receipt_and_settle",
        args: (91u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    let wrong_actor = Address::generate(&f.env);
    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &wrong_actor,
            invoke: &invoke,
        }])
        .try_accept_receipt_and_settle(&91, &1);
    assert!(result.is_err());
    assert_eq!(
        f.client().get_receipt(&91, &1).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(header(&f, 91), po_before);
    assert_eq!(
        (f.client().get_line(&91, &1), f.client().get_line(&91, &2)),
        lines_before
    );
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract)
        ),
        balances_before
    );

    let reject_invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (91u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &reject_invoke,
        }])
        .reject_receipt(&91, &1);
    let rejected_header = header(&f, 91);
    let rejected_lines = (f.client().get_line(&91, &1), f.client().get_line(&91, &2));
    let result = f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&91, &1);
    assert!(result.is_err());
    assert_eq!(
        f.client().get_receipt(&91, &1).status,
        ReceiptStatus::Rejected
    );
    assert_eq!(header(&f, 91), rejected_header);
    assert_eq!(
        (f.client().get_line(&91, &1), f.client().get_line(&91, &2)),
        rejected_lines
    );
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract)
        ),
        balances_before
    );
}

#[test]
fn only_recorded_buyer_can_trigger_settlement() {
    let f = fixture();
    funded_flagship(&f, 210);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 210, 1, &quantities);
    let po_before = header(&f, 210);
    let balances_before = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "accept_receipt_and_settle",
        args: (210u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };

    let supplier_result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &invoke,
        }])
        .try_accept_receipt_and_settle(&210, &1);
    assert!(
        matches!(supplier_result, Err(Err(_))),
        "supplier cannot satisfy buyer authorization"
    );
    assert_settlement_unchanged(&f, 210, 1, po_before.clone(), balances_before);

    let third_party = Address::generate(&f.env);
    let third_party_result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &third_party,
            invoke: &invoke,
        }])
        .try_accept_receipt_and_settle(&210, &1);
    assert!(
        matches!(third_party_result, Err(Err(_))),
        "third party cannot satisfy buyer authorization"
    );
    assert_settlement_unchanged(&f, 210, 1, po_before, balances_before);

    assert_eq!(authorized_settle(&f, 210, 1), 56);
    assert_eq!(
        f.client().get_receipt(&210, &1).status,
        ReceiptStatus::Settled
    );
    assert_eq!(header(&f, 210).paid_value, 56);
    assert_eq!(token_balance(&f, &f.supplier), balances_before.1 + 56);
    assert_eq!(token_balance(&f, &f.contract), balances_before.2 - 56);
}

#[test]
fn settled_receipt_cannot_be_paid_twice() {
    let f = fixture();
    funded_flagship(&f, 92);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 92, 1, &quantities);
    assert_eq!(authorized_settle(&f, 92, 1), 56);
    let balances = (
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );
    let po = header(&f, 92);
    let a = f.client().get_line(&92, &1);
    let b = f.client().get_line(&92, &2);
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&92, &1)
        .is_err());
    assert_eq!(
        (
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract)
        ),
        balances
    );
    assert_eq!(header(&f, 92), po);
    assert_eq!(f.client().get_line(&92, &1), a);
    assert_eq!(f.client().get_line(&92, &2), b);
    assert_eq!(
        f.client().get_receipt(&92, &1).status,
        ReceiptStatus::Settled
    );
}

#[test]
fn settlement_lookup_failures_preserve_po_receipts_lines_and_balances() {
    let f = fixture();
    funded_flagship(&f, 215);

    let po_before = header(&f, 215);
    let lines_before = (f.client().get_line(&215, &1), f.client().get_line(&215, &2));
    let balances_before = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );

    assert_eq!(
        f.client()
            .mock_all_auths()
            .try_accept_receipt_and_settle(&999, &1),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(header(&f, 215), po_before);
    assert_eq!(
        (f.client().get_line(&215, &1), f.client().get_line(&215, &2)),
        lines_before
    );
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract)
        ),
        balances_before
    );

    assert_eq!(
        f.client()
            .mock_all_auths()
            .try_accept_receipt_and_settle(&215, &404),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(header(&f, 215), po_before);
    assert_eq!(
        (f.client().get_line(&215, &1), f.client().get_line(&215, &2)),
        lines_before
    );
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract)
        ),
        balances_before
    );
}

#[test]
fn stale_receipt_is_revalidated_against_current_accepted_quantity() {
    let f = fixture();
    funded_flagship(&f, 93);
    let six = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6
        }
    ];
    let five = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 5
        }
    ];
    authorized_submit(&f, 93, 1, &six);
    authorized_submit(&f, 93, 2, &five);
    assert_eq!(f.client().receipt_value(&93, &1), 36);
    assert_eq!(f.client().receipt_value(&93, &2), 30);
    assert_eq!(authorized_settle(&f, 93, 1), 36);
    let supplier = token_balance(&f, &f.supplier);
    let contract = token_balance(&f, &f.contract);
    let paid = header(&f, 93).paid_value;
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&93, &2)
        .is_err());
    assert_eq!(
        f.client().get_receipt(&93, &2).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(f.client().get_line(&93, &1).accepted_quantity, 6);
    assert_eq!(header(&f, 93).paid_value, paid);
    assert_eq!(token_balance(&f, &f.supplier), supplier);
    assert_eq!(token_balance(&f, &f.contract), contract);
}

#[test]
fn competing_receipt_fails_preflight_after_remaining_quantity_is_consumed() {
    let f = fixture();
    funded_flagship(&f, 216);
    let six = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6,
        },
    ];
    let five = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 5,
        },
    ];
    authorized_submit(&f, 216, 1, &six);
    authorized_submit(&f, 216, 2, &five);
    assert_eq!(f.client().receipt_value(&216, &1), 36);
    assert_eq!(f.client().receipt_value(&216, &2), 30);

    assert_eq!(authorized_settle(&f, 216, 1), 36);
    let po_before = header(&f, 216);
    let lines_before = (f.client().get_line(&216, &1), f.client().get_line(&216, &2));
    let balances_before = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );

    assert_eq!(
        f.client().try_receipt_value(&216, &2),
        Err(Ok(PoError::QuantityExceedsRemaining))
    );
    assert_eq!(
        f.client().get_receipt(&216, &2).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(header(&f, 216), po_before);
    assert_eq!(
        (f.client().get_line(&216, &1), f.client().get_line(&216, &2)),
        lines_before
    );
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract)
        ),
        balances_before
    );
}

#[test]
fn stale_multi_line_receipt_fails_without_partial_line_settlement() {
    let f = fixture();
    funded_flagship(&f, 94);
    let six_b = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 6
        }
    ];
    let mixed = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 3
        },
    ];
    authorized_submit(&f, 94, 1, &six_b);
    authorized_submit(&f, 94, 2, &mixed);
    assert_eq!(authorized_settle(&f, 94, 1), 30);
    let supplier = token_balance(&f, &f.supplier);
    let contract = token_balance(&f, &f.contract);
    let paid = header(&f, 94).paid_value;
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&94, &2)
        .is_err());
    assert_eq!(
        f.client().get_receipt(&94, &2).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(f.client().get_line(&94, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&94, &2).accepted_quantity, 6);
    assert_eq!(header(&f, 94).paid_value, paid);
    assert_eq!(token_balance(&f, &f.supplier), supplier);
    assert_eq!(token_balance(&f, &f.contract), contract);
}

#[test]
fn exact_remaining_quantity_settles_and_further_positive_delta_is_rejected() {
    let f = fixture();
    funded_flagship(&f, 95);
    let six = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6
        }
    ];
    authorized_submit(&f, 95, 1, &six);
    assert_eq!(authorized_settle(&f, 95, 1), 36);
    let four = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4
        }
    ];
    authorized_submit(&f, 95, 2, &four);
    assert_eq!(authorized_settle(&f, 95, 2), 24);
    assert_eq!(f.client().get_line(&95, &1).accepted_quantity, 10);
    assert_eq!(header(&f, 95).paid_value, 60);
    let one = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1
        }
    ];
    assert!(f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&95, &3, &one)
        .is_err());
    assert!(f.client().try_get_receipt(&95, &3).is_err());
}

#[test]
fn settlement_requires_funded_po_state() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 101, &lines);
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&101, &1)
        .is_err());
    authorized_accept(&f, 101);
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&101, &1)
        .is_err());
    assert_eq!(header(&f, 101).funded_value, 0);
    assert_eq!(header(&f, 101).status, PoStatus::Accepted);
    assert_eq!(token_balance(&f, &f.contract), 0);
}

#[test]
fn settlement_keeps_shared_token_po_accounting_isolated() {
    let f = fixture();
    funded_flagship(&f, 96);
    funded_flagship(&f, 97);
    let before_contract = token_balance(&f, &f.contract);
    let before_supplier = token_balance(&f, &f.supplier);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 96, 1, &quantities);
    assert_eq!(authorized_settle(&f, 96, 1), 56);
    assert_eq!(header(&f, 96).paid_value, 56);
    assert_eq!(header(&f, 97).paid_value, 0);
    assert_eq!(f.client().get_line(&97, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&97, &2).accepted_quantity, 0);
    assert_eq!(token_balance(&f, &f.contract), before_contract - 56);
    assert_eq!(token_balance(&f, &f.supplier), before_supplier + 56);
}

#[test]
fn unrelated_preexisting_balance_does_not_change_per_po_paid_accounting() {
    let f = fixture();
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.contract, &25);
    funded_flagship(&f, 98);
    assert_eq!(header(&f, 98).paid_value, 0);
    assert_eq!(token_balance(&f, &f.contract), 125);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 98, 1, &quantities);
    assert_eq!(authorized_settle(&f, 98, 1), 56);
    assert_eq!(header(&f, 98).paid_value, 56);
    assert_eq!(header(&f, 98).funded_value, 100);
    assert_eq!(token_balance(&f, &f.contract), 69);
}

#[test]
fn maximum_reachable_receipt_value_settles_without_overflow() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 1,
            unit_price: i128::MAX
        },
    ];
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().mint(&f.buyer, &i128::MAX);
    create_and_accept(&f, 99, &lines);
    f.client().mock_all_auths().fund_po(&99);
    let one = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1
        }
    ];
    authorized_submit(&f, 99, 1, &one);
    assert_eq!(authorized_settle(&f, 99, 1), i128::MAX);
    assert_eq!(header(&f, 99).paid_value, i128::MAX);
    assert_eq!(f.client().get_line(&99, &1).accepted_quantity, 1);
    assert_eq!(token_balance(&f, &f.supplier), i128::MAX);
    assert_eq!(token_balance(&f, &f.contract), 0);
}

#[test]
fn failed_sac_outgoing_authorization_rolls_back_product_settlement() {
    let env = Env::default();
    env.ledger()
        .set_min_persistent_entry_ttl(CURRENT_NETWORK_MIN_PERSISTENT_TTL_LEDGERS);
    env.ledger()
        .set_max_entry_ttl(CURRENT_NETWORK_MAX_TTL_LEDGERS);
    let buyer = Address::generate(&env);
    let supplier = Address::generate(&env);
    let issuer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(issuer);
    let issuer_control = sac.issuer();
    issuer_control.set_flag(IssuerFlags::RequiredFlag);
    issuer_control.set_flag(IssuerFlags::RevocableFlag);
    let token = sac.address();
    let contract = env.register(PoSettlement, ());
    let f = Fixture {
        env,
        contract,
        buyer,
        supplier,
        token,
    };
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().set_authorized(&f.buyer, &true);
    admin.mock_all_auths().set_authorized(&f.supplier, &true);
    admin.mock_all_auths().set_authorized(&f.contract, &true);
    admin.mock_all_auths().mint(&f.buyer, &100);
    let lines = valid_lines(&f.env);
    create_and_accept(&f, 100, &lines);
    f.client().mock_all_auths().fund_po(&100);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 100, 1, &quantities);

    let po_before = header(&f, 100);
    let line_a_before = f.client().get_line(&100, &1);
    let line_b_before = f.client().get_line(&100, &2);
    let receipt_before = f.client().get_receipt(&100, &1);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);
    let instance_ttl = f.env.deployer().get_contract_instance_ttl(&f.contract);
    let advance_to_threshold = instance_ttl - TTL_RENEW_THRESHOLD_LEDGERS + 1;
    f.env
        .ledger()
        .set_sequence_number(f.env.ledger().sequence() + advance_to_threshold);
    let ttl_before = [
        persistent_ttl(&f, &crate::DataKey::Header(100)),
        persistent_ttl(&f, &crate::DataKey::Line(100, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(100, 2)),
        persistent_ttl(&f, &crate::DataKey::Receipt(100, 1)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(100, 1, 1)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(100, 1, 2)),
    ];
    assert!(ttl_before
        .iter()
        .all(|ttl| *ttl < TTL_RENEW_THRESHOLD_LEDGERS));
    let instance_ttl_before = f.env.deployer().get_contract_instance_ttl(&f.contract);
    let code_ttl_before = f.env.deployer().get_contract_code_ttl(&f.contract);
    assert!(instance_ttl_before < TTL_RENEW_THRESHOLD_LEDGERS);
    assert!(code_ttl_before < TTL_RENEW_THRESHOLD_LEDGERS);
    admin.mock_all_auths().set_authorized(&f.contract, &false);

    let result = f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&100, &1);
    assert!(result.is_err());
    assert_eq!(
        f.env.deployer().get_contract_instance_ttl(&f.contract),
        instance_ttl_before
    );
    assert_eq!(
        f.env.deployer().get_contract_code_ttl(&f.contract),
        code_ttl_before
    );
    assert_eq!(header(&f, 100), po_before);
    assert_eq!(f.client().get_line(&100, &1), line_a_before);
    assert_eq!(f.client().get_line(&100, &2), line_b_before);
    assert_eq!(f.client().get_receipt(&100, &1), receipt_before);
    assert_eq!(
        f.client().get_receipt(&100, &1).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
    let ttl_after = [
        persistent_ttl(&f, &crate::DataKey::Header(100)),
        persistent_ttl(&f, &crate::DataKey::Line(100, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(100, 2)),
        persistent_ttl(&f, &crate::DataKey::Receipt(100, 1)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(100, 1, 1)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(100, 1, 2)),
    ];
    assert_eq!(ttl_after, ttl_before);
}

// Preserve the Stage 2A contract-invocation rollback proof unchanged in scope.
#[test]
fn successful_transfer_commits_marker_and_exact_token_movement() {
    let env = Env::default();
    let issuer = Address::generate(&env);
    let token_address = env
        .register_stellar_asset_contract_v2(issuer.clone())
        .address();
    let probe_address = env.register(AtomicityProbe, ());
    let supplier = Address::generate(&env);
    let admin = StellarAssetClient::new(&env, &token_address);
    let token = TokenClient::new(&env, &token_address);
    let probe = AtomicityProbeClient::new(&env, &probe_address);
    env.mock_all_auths();
    admin.mint(&probe_address, &100);

    assert_eq!(probe.marker(), 0);
    assert_eq!(token.balance(&supplier), 0);
    assert_eq!(token.balance(&probe_address), 100);
    probe.settle(&token_address, &supplier, &37, &9);
    assert_eq!(token.balance(&supplier), 37);
    assert_eq!(token.balance(&probe_address), 63);
    assert_eq!(probe.marker(), 9);
}

#[test]
fn insufficient_balance_fails_and_rolls_back_marker_and_balances() {
    let env = Env::default();
    let issuer = Address::generate(&env);
    let token_address = env.register_stellar_asset_contract_v2(issuer).address();
    let probe_address = env.register(AtomicityProbe, ());
    let supplier = Address::generate(&env);
    let admin = StellarAssetClient::new(&env, &token_address);
    let token = TokenClient::new(&env, &token_address);
    let probe = AtomicityProbeClient::new(&env, &probe_address);
    env.mock_all_auths();
    admin.mint(&probe_address, &100);

    assert_eq!(probe.marker(), 0);
    assert_eq!(token.balance(&supplier), 0);
    assert_eq!(token.balance(&probe_address), 100);
    assert!(probe
        .try_settle(&token_address, &supplier, &101, &77)
        .is_err());
    assert_eq!(token.balance(&supplier), 0);
    assert_eq!(token.balance(&probe_address), 100);
    assert_eq!(probe.marker(), 0);
}

#[test]
fn final_settlement_automatically_closes_and_terminal_state_blocks_mutations() {
    let f = fixture();
    funded_flagship(&f, 201);
    let first = valid_receipt(&f);
    authorized_submit(&f, 201, 1, &first);
    assert_eq!(authorized_settle(&f, 201, 1), 56);
    assert_eq!(header(&f, 201).status, PoStatus::Funded);
    assert_po_conservation(&f, 201);

    let final_quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 4
        },
    ];
    authorized_submit(&f, 201, 2, &final_quantities);
    let stale_quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1
        },
    ];
    authorized_submit(&f, 201, 3, &stale_quantities);

    let supplier_before_final = token_balance(&f, &f.supplier);
    let contract_before_final = token_balance(&f, &f.contract);
    assert_eq!(authorized_settle(&f, 201, 2), 44);

    let po = header(&f, 201);
    assert_eq!(po.status, PoStatus::Closed);
    assert_eq!(po.funded_value, 100);
    assert_eq!(po.paid_value, 100);
    assert_eq!(po.refunded_value, 0);
    assert_eq!(f.client().get_line(&201, &1).accepted_quantity, 10);
    assert_eq!(f.client().get_line(&201, &2).accepted_quantity, 8);
    assert_eq!(
        f.client().get_receipt(&201, &1).status,
        ReceiptStatus::Settled
    );
    assert_eq!(
        f.client().get_receipt(&201, &2).status,
        ReceiptStatus::Settled
    );
    assert_eq!(
        f.client().get_receipt(&201, &3).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(token_balance(&f, &f.supplier), supplier_before_final + 44);
    assert_eq!(token_balance(&f, &f.contract), contract_before_final - 44);
    assert_po_conservation(&f, 201);

    let balance_snapshot = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );
    assert!(f.client().mock_all_auths().try_fund_po(&201).is_err());
    assert!(f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&201, &4, &stale_quantities)
        .is_err());
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&201, &3)
        .is_err());
    assert!(f.client().mock_all_auths().try_cancel_po(&201).is_err());
    assert_eq!(
        balance_snapshot,
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract),
        )
    );
    assert_eq!(header(&f, 201), po);
    assert_eq!(
        f.client().get_receipt(&201, &3).status,
        ReceiptStatus::Submitted
    );
}

#[test]
fn failed_final_supplier_transfer_rolls_back_closeout_and_all_settlement_writes() {
    let env = Env::default();
    let buyer = Address::generate(&env);
    let supplier = Address::generate(&env);
    let issuer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(issuer);
    let issuer_control = sac.issuer();
    issuer_control.set_flag(IssuerFlags::RequiredFlag);
    issuer_control.set_flag(IssuerFlags::RevocableFlag);
    let token = sac.address();
    let contract = env.register(PoSettlement, ());
    let f = Fixture {
        env,
        contract,
        buyer,
        supplier,
        token,
    };
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().set_authorized(&f.buyer, &true);
    admin.mock_all_auths().set_authorized(&f.supplier, &true);
    admin.mock_all_auths().set_authorized(&f.contract, &true);
    admin.mock_all_auths().mint(&f.buyer, &100);
    let lines = valid_lines(&f.env);
    create_and_accept(&f, 202, &lines);
    f.client().mock_all_auths().fund_po(&202);
    let partial = valid_receipt(&f);
    authorized_submit(&f, 202, 1, &partial);
    assert_eq!(authorized_settle(&f, 202, 1), 56);
    let final_quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 4
        },
    ];
    authorized_submit(&f, 202, 2, &final_quantities);

    let po_before = header(&f, 202);
    let line_a_before = f.client().get_line(&202, &1);
    let line_b_before = f.client().get_line(&202, &2);
    let receipt_before = f.client().get_receipt(&202, &2);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);
    let ttl_before = [
        persistent_ttl(&f, &crate::DataKey::Header(202)),
        persistent_ttl(&f, &crate::DataKey::Line(202, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(202, 2)),
        persistent_ttl(&f, &crate::DataKey::Receipt(202, 2)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(202, 2, 1)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(202, 2, 2)),
    ];
    let to_threshold = ttl_before[1] - TTL_RENEW_THRESHOLD_LEDGERS + 1;
    f.env
        .ledger()
        .set_sequence_number(f.env.ledger().sequence() + to_threshold);
    let ttl_before = [
        persistent_ttl(&f, &crate::DataKey::Header(202)),
        persistent_ttl(&f, &crate::DataKey::Line(202, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(202, 2)),
        persistent_ttl(&f, &crate::DataKey::Receipt(202, 2)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(202, 2, 1)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(202, 2, 2)),
    ];
    assert!(ttl_before
        .iter()
        .all(|ttl| *ttl < TTL_RENEW_THRESHOLD_LEDGERS));
    admin.mock_all_auths().set_authorized(&f.contract, &false);

    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&202, &2)
        .is_err());
    assert_eq!(header(&f, 202), po_before);
    assert_eq!(header(&f, 202).status, PoStatus::Funded);
    assert_eq!(f.client().get_line(&202, &1), line_a_before);
    assert_eq!(f.client().get_line(&202, &2), line_b_before);
    assert_eq!(f.client().get_receipt(&202, &2), receipt_before);
    assert_eq!(
        f.client().get_receipt(&202, &2).status,
        ReceiptStatus::Submitted
    );
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
    let ttl_after = [
        persistent_ttl(&f, &crate::DataKey::Header(202)),
        persistent_ttl(&f, &crate::DataKey::Line(202, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(202, 2)),
        persistent_ttl(&f, &crate::DataKey::Receipt(202, 2)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(202, 2, 1)),
        persistent_ttl(&f, &crate::DataKey::ReceiptLine(202, 2, 2)),
    ];
    assert_eq!(ttl_after, ttl_before);
    assert_po_conservation(&f, 202);
}

#[test]
fn accepted_unfunded_po_cancels_with_both_parties_and_no_refund() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    create_and_accept(&f, 203, &lines);
    let balances_before = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );

    authorized_cancel(&f, 203);
    assert!(f
        .env
        .events()
        .all()
        .filter_by_contract(&f.contract)
        .events()
        .is_empty());
    let po = header(&f, 203);
    assert_eq!(po.status, PoStatus::Cancelled);
    assert_eq!(po.funded_value, 0);
    assert_eq!(po.paid_value, 0);
    assert_eq!(po.refunded_value, 0);
    assert_eq!(
        balances_before,
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract),
        )
    );
    assert!(f.client().mock_all_auths().try_cancel_po(&203).is_err());
    let quantities = valid_receipt(&f);
    assert!(f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&203, &1, &quantities)
        .is_err());
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&203, &1)
        .is_err());
    assert_po_conservation(&f, 203);
}

#[test]
fn cancellation_requires_buyer_and_supplier_authorization() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    create_and_accept(&f, 204, &lines);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "cancel_po",
        args: (204_u64,).into_val(&f.env),
        sub_invokes: &[],
    };

    assert!(f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .try_cancel_po(&204)
        .is_err());
    assert!(f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &invoke,
        }])
        .try_cancel_po(&204)
        .is_err());
    let unrelated = Address::generate(&f.env);
    assert!(f
        .client()
        .mock_auths(&[MockAuth {
            address: &unrelated,
            invoke: &invoke,
        }])
        .try_cancel_po(&204)
        .is_err());
    assert_eq!(header(&f, 204).status, PoStatus::Accepted);
    assert_eq!(header(&f, 204).funded_value, 0);
    assert_eq!(header(&f, 204).refunded_value, 0);
}

#[test]
fn partial_settlement_mutual_cancel_refunds_only_remaining_value_and_pending_receipts_are_inert() {
    let f = fixture();
    funded_flagship(&f, 205);
    let first = valid_receipt(&f);
    authorized_submit(&f, 205, 1, &first);
    assert_eq!(authorized_settle(&f, 205, 1), 56);
    let pending = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1
        },
    ];
    authorized_submit(&f, 205, 2, &pending);
    let buyer_before_cancel = token_balance(&f, &f.buyer);
    let supplier_before_cancel = token_balance(&f, &f.supplier);
    let contract_before_cancel = token_balance(&f, &f.contract);
    let accepted_a = f.client().get_line(&205, &1).accepted_quantity;
    let accepted_b = f.client().get_line(&205, &2).accepted_quantity;

    authorized_cancel(&f, 205);
    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "po_refunded").into_val(&f.env),
                    205_u64.into_val(&f.env),
                ],
                (f.buyer.clone(), 44_i128).into_val(&f.env),
            ),
        ]
    );
    let po = header(&f, 205);
    assert_eq!(po.status, PoStatus::Cancelled);
    assert_eq!(po.funded_value, 100);
    assert_eq!(po.paid_value, 56);
    assert_eq!(po.refunded_value, 44);
    assert_eq!(f.client().get_line(&205, &1).accepted_quantity, accepted_a);
    assert_eq!(f.client().get_line(&205, &2).accepted_quantity, accepted_b);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before_cancel + 44);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before_cancel);
    assert_eq!(token_balance(&f, &f.contract), contract_before_cancel - 44);
    assert_eq!(
        f.client().get_receipt(&205, &1).status,
        ReceiptStatus::Settled
    );
    assert_eq!(
        f.client().get_receipt(&205, &2).status,
        ReceiptStatus::Submitted
    );
    assert!(f.client().mock_all_auths().try_cancel_po(&205).is_err());
    assert!(f.client().mock_all_auths().try_fund_po(&205).is_err());
    let another = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1
        },
    ];
    assert!(f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&205, &3, &another)
        .is_err());
    assert!(f
        .client()
        .mock_all_auths()
        .try_accept_receipt_and_settle(&205, &2)
        .is_err());
    assert_po_conservation(&f, 205);
}

#[test]
fn fresh_funded_mutual_cancel_refunds_full_value() {
    let f = fixture();
    funded_flagship(&f, 206);
    let buyer_before_cancel = token_balance(&f, &f.buyer);
    let supplier_before_cancel = token_balance(&f, &f.supplier);
    let contract_before_cancel = token_balance(&f, &f.contract);

    authorized_cancel(&f, 206);

    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "po_refunded").into_val(&f.env),
                    206_u64.into_val(&f.env),
                ],
                (f.buyer.clone(), 100_i128).into_val(&f.env),
            ),
        ]
    );
    let po = header(&f, 206);
    assert_eq!(po.status, PoStatus::Cancelled);
    assert_eq!(po.paid_value, 0);
    assert_eq!(po.refunded_value, po.total_value);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before_cancel + 100);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before_cancel);
    assert_eq!(token_balance(&f, &f.contract), contract_before_cancel - 100);
    assert_eq!(token_balance(&f, &f.supplier), 0);
    assert_po_conservation(&f, 206);
}

#[test]
fn get_po_refunded_value_returns_correct_values_across_lifecycle_states() {
    let f = fixture();

    // 1. Draft PO: no refund has occurred.
    let draft_lines = valid_lines(&f.env);
    authorized_create(&f, 301, &draft_lines);

    assert_eq!(f.client().get_po_refunded_value(&301), 0);

    // 2. Accepted PO: no refund has occurred.
    authorized_accept(&f, 301);

    assert_eq!(f.client().get_po_refunded_value(&301), 0);

    // 3. Funded PO: no refund has occurred.
    funded_flagship(&f, 302);

    assert_eq!(f.client().get_po_refunded_value(&302), 0);

    // 4. Closed PO: full settlement, no refund.
    funded_flagship(&f, 303);

    let full_delivery = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];

    authorized_submit(&f, 303, 1, &full_delivery);

    assert_eq!(authorized_settle(&f, 303, 1), 100);
    assert_eq!(header(&f, 303).status, PoStatus::Closed);
    assert_eq!(f.client().get_po_refunded_value(&303), 0);

    // 5. Accepted -> Cancelled without funding: no refund.
    let unfunded_lines = valid_lines(&f.env);
    create_and_accept(&f, 304, &unfunded_lines);

    authorized_cancel(&f, 304);

    assert_eq!(header(&f, 304).status, PoStatus::Cancelled);
    assert_eq!(f.client().get_po_refunded_value(&304), 0);

    // 6. Funded -> Cancelled without prior settlements:
    // the complete funded amount must be refunded.
    funded_flagship(&f, 305);

    authorized_cancel(&f, 305);

    assert_eq!(header(&f, 305).status, PoStatus::Cancelled);
    assert_eq!(header(&f, 305).paid_value, 0);
    assert_eq!(f.client().get_po_refunded_value(&305), 100);

    // 7. Funded -> Partially settled -> Cancelled:
    // only the unpaid balance must be refunded.
    funded_flagship(&f, 306);

    let partial_delivery = valid_receipt(&f);
    authorized_submit(&f, 306, 1, &partial_delivery);

    assert_eq!(authorized_settle(&f, 306, 1), 56);

    authorized_cancel(&f, 306);

    let cancelled_po = header(&f, 306);

    assert_eq!(cancelled_po.status, PoStatus::Cancelled);
    assert_eq!(cancelled_po.funded_value, 100);
    assert_eq!(cancelled_po.paid_value, 56);
    assert_eq!(cancelled_po.refunded_value, 44);

    assert_eq!(f.client().get_po_refunded_value(&306), 44);
}

#[test]
fn get_po_refunded_value_returns_not_found_for_unknown_po() {
    let f = fixture();

    assert_eq!(
        f.client().try_get_po_refunded_value(&999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn failed_refund_transfer_rolls_back_mutual_cancellation() {
    let env = Env::default();
    let buyer = Address::generate(&env);
    let supplier = Address::generate(&env);
    let issuer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(issuer);
    let issuer_control = sac.issuer();
    issuer_control.set_flag(IssuerFlags::RequiredFlag);
    issuer_control.set_flag(IssuerFlags::RevocableFlag);
    let token = sac.address();
    let contract = env.register(PoSettlement, ());
    let f = Fixture {
        env,
        contract,
        buyer,
        supplier,
        token,
    };
    let admin = StellarAssetClient::new(&f.env, &f.token);
    admin.mock_all_auths().set_authorized(&f.buyer, &true);
    admin.mock_all_auths().set_authorized(&f.supplier, &true);
    admin.mock_all_auths().set_authorized(&f.contract, &true);
    admin.mock_all_auths().mint(&f.buyer, &1_000);
    let lines = valid_lines(&f.env);
    create_and_accept(&f, 206, &lines);
    f.client().mock_all_auths().fund_po(&206);
    let first = valid_receipt(&f);
    authorized_submit(&f, 206, 1, &first);
    assert_eq!(authorized_settle(&f, 206, 1), 56);

    let po_before = header(&f, 206);
    let line_a_before = f.client().get_line(&206, &1);
    let line_b_before = f.client().get_line(&206, &2);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);
    let ttl_before = [
        persistent_ttl(&f, &crate::DataKey::Header(206)),
        persistent_ttl(&f, &crate::DataKey::Line(206, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(206, 2)),
    ];
    let to_threshold = ttl_before[1] - TTL_RENEW_THRESHOLD_LEDGERS + 1;
    f.env
        .ledger()
        .set_sequence_number(f.env.ledger().sequence() + to_threshold);
    let ttl_before = [
        persistent_ttl(&f, &crate::DataKey::Header(206)),
        persistent_ttl(&f, &crate::DataKey::Line(206, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(206, 2)),
    ];
    assert!(ttl_before
        .iter()
        .all(|ttl| *ttl < TTL_RENEW_THRESHOLD_LEDGERS));
    admin.mock_all_auths().set_authorized(&f.contract, &false);

    assert!(f.client().mock_all_auths().try_cancel_po(&206).is_err());
    assert!(f
        .env
        .events()
        .all()
        .filter_by_contract(&f.contract)
        .events()
        .is_empty());
    assert_eq!(header(&f, 206), po_before);
    assert_eq!(header(&f, 206).status, PoStatus::Funded);
    assert_eq!(header(&f, 206).refunded_value, 0);
    assert_eq!(f.client().get_line(&206, &1), line_a_before);
    assert_eq!(f.client().get_line(&206, &2), line_b_before);
    assert_eq!(f.client().get_line(&206, &1).accepted_quantity, 6);
    assert_eq!(f.client().get_line(&206, &2).accepted_quantity, 4);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
    let ttl_after = [
        persistent_ttl(&f, &crate::DataKey::Header(206)),
        persistent_ttl(&f, &crate::DataKey::Line(206, 1)),
        persistent_ttl(&f, &crate::DataKey::Line(206, 2)),
    ];
    assert_eq!(ttl_after, ttl_before);
    assert_po_conservation(&f, 206);
}

#[test]
fn cancellation_state_and_conservation_are_isolated_per_po_with_shared_token() {
    let f = fixture();
    funded_flagship(&f, 207);
    funded_flagship(&f, 208);
    let first = valid_receipt(&f);
    authorized_submit(&f, 207, 1, &first);
    assert_eq!(authorized_settle(&f, 207, 1), 56);
    assert_eq!(header(&f, 208).paid_value, 0);
    assert_eq!(header(&f, 208).refunded_value, 0);
    assert_eq!(f.client().get_line(&208, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&208, &2).accepted_quantity, 0);
    authorized_cancel(&f, 207);

    let cancelled = header(&f, 207);
    let untouched = header(&f, 208);
    assert_eq!(cancelled.status, PoStatus::Cancelled);
    assert_eq!(cancelled.paid_value, 56);
    assert_eq!(cancelled.refunded_value, 44);
    assert_eq!(untouched.status, PoStatus::Funded);
    assert_eq!(untouched.funded_value, 100);
    assert_eq!(untouched.paid_value, 0);
    assert_eq!(untouched.refunded_value, 0);
    assert_eq!(token_balance(&f, &f.contract), 100);
    assert_po_conservation(&f, 207);
    assert_po_conservation(&f, 208);
}

#[test]
fn three_sequential_partial_receipts_reach_closed_state() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 10,
            unit_price: 6,
        },
        LineInput {
            line_id: 2,
            ordered_quantity: 20,
            unit_price: 5,
        },
    ];
    create_funded_po(&f, 210, &lines);
    let initial_buyer = token_balance(&f, &f.buyer);
    let initial_supplier = token_balance(&f, &f.supplier);
    let initial_contract = token_balance(&f, &f.contract);
    let funded = header(&f, 210);
    assert_eq!(funded.status, PoStatus::Funded);
    assert_eq!(funded.total_value, 160);
    assert_eq!(funded.funded_value, 160);
    assert_eq!(funded.paid_value, 0);
    assert_eq!(f.client().get_po_paid_value(&210), 0);

    let r1 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 5,
        },
    ];
    authorized_submit(&f, 210, 1, &r1);
    assert_eq!(authorized_settle(&f, 210, 1), 30);
    assert_eq!(f.client().get_line(&210, &1).accepted_quantity, 5);
    assert_eq!(f.client().get_line(&210, &2).accepted_quantity, 0);
    let after_r1 = header(&f, 210);
    assert_eq!(after_r1.status, PoStatus::Funded);
    assert_eq!(after_r1.paid_value, 30);
    assert_eq!(f.client().get_po_paid_value(&210), 30);
    assert_eq!(
        f.client().get_receipt(&210, &1).status,
        ReceiptStatus::Settled
    );
    assert_eq!(token_balance(&f, &f.buyer), initial_buyer);
    assert_eq!(token_balance(&f, &f.supplier), initial_supplier + 30);
    assert_eq!(token_balance(&f, &f.contract), initial_contract - 30);

    let r2 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 5,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 10,
        },
    ];
    authorized_submit(&f, 210, 2, &r2);
    assert_eq!(authorized_settle(&f, 210, 2), 80);
    assert_eq!(f.client().get_line(&210, &1).accepted_quantity, 10);
    assert_eq!(f.client().get_line(&210, &2).accepted_quantity, 10);
    let after_r2 = header(&f, 210);
    assert_eq!(after_r2.status, PoStatus::Funded);
    assert_eq!(after_r2.paid_value, 110);
    assert_eq!(f.client().get_po_paid_value(&210), 110);
    assert_eq!(
        f.client().get_receipt(&210, &2).status,
        ReceiptStatus::Settled
    );
    assert_eq!(token_balance(&f, &f.buyer), initial_buyer);
    assert_eq!(token_balance(&f, &f.supplier), initial_supplier + 110);
    assert_eq!(token_balance(&f, &f.contract), initial_contract - 110);

    let r3 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 10,
        },
    ];
    authorized_submit(&f, 210, 3, &r3);
    assert_eq!(authorized_settle(&f, 210, 3), 50);
    assert_eq!(f.client().get_line(&210, &1).accepted_quantity, 10);
    assert_eq!(f.client().get_line(&210, &2).accepted_quantity, 20);
    let closed = header(&f, 210);
    assert_eq!(closed.status, PoStatus::Closed);
    assert_eq!(closed.total_value, 160);
    assert_eq!(closed.funded_value, 160);
    assert_eq!(closed.paid_value, 160);
    assert_eq!(f.client().get_po_paid_value(&210), closed.total_value);
    assert_eq!(closed.refunded_value, 0);
    assert_eq!(
        f.client().get_receipt(&210, &3).status,
        ReceiptStatus::Settled
    );
    assert_eq!(token_balance(&f, &f.buyer), initial_buyer);
    assert_eq!(token_balance(&f, &f.supplier), initial_supplier + 160);
    assert_eq!(token_balance(&f, &f.contract), initial_contract - 160);
    assert_eq!(independently_calculate_accepted_value(&f, 210), 160);
    assert_po_conservation(&f, 210);
}

#[test]
fn get_line_nonexistent_po_returns_not_found() {
    let f = fixture();
    let existing_po_id = 211;
    let line_id = 1;
    authorized_create(&f, existing_po_id, &valid_lines(&f.env));

    let client = f.client();
    assert_eq!(client.get_line(&existing_po_id, &line_id).line_id, line_id);
    assert_eq!(
        client.try_get_line(&7777, &line_id),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn querying_unknown_line_id_returns_not_found() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 211, &lines);

    let result = f.client().try_get_line(&211, &99);
    assert!(
        matches!(result, Err(Ok(PoError::UnknownPoLine))),
        "expected PoError::UnknownPoLine for line 99, got {result:?}"
    );
    assert_eq!(f.client().get_line(&211, &1).ordered_quantity, 10);
    assert_eq!(f.client().get_line(&211, &2).ordered_quantity, 8);
}

#[test]
fn draft_and_unknown_pos_cannot_be_cancelled() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 209, &lines);
    assert!(f.client().mock_all_auths().try_cancel_po(&209).is_err());
    assert!(f.client().mock_all_auths().try_cancel_po(&999).is_err());
    assert_eq!(header(&f, 209).status, PoStatus::Draft);
    assert!(f.client().try_get_po(&999).is_err());
}

#[test]
fn draft_po_cannot_be_mutually_cancelled() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 210, &lines);
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "cancel_po",
        args: (210_u64,).into_val(&f.env),
        sub_invokes: &[],
    };

    let result = f
        .client()
        .mock_auths(&[
            MockAuth {
                address: &f.buyer,
                invoke: &invoke,
            },
            MockAuth {
                address: &f.supplier,
                invoke: &invoke,
            },
        ])
        .try_cancel_po(&210);

    assert_eq!(result, Err(Ok(PoError::InvalidState)));
    assert_eq!(header(&f, 210).status, PoStatus::Draft);
}

#[test]
fn get_receipt_line_unknown_returns_not_found() {
    let f = fixture();
    funded_flagship(&f, 211);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 211, 1, &quantities);

    let client = f.client();
    assert_eq!(client.get_receipt_line(&211, &1, &1).quantity_delta, 6);
    assert_eq!(
        client.try_get_receipt_line(&211, &1, &99),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        client.try_get_receipt_line(&211, &99, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}

#[test]
fn closed_po_cannot_be_funded() {
    let f = fixture();
    funded_flagship(&f, 212);
    let full_receipt = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 212, 1, &full_receipt);
    assert_eq!(authorized_settle(&f, 212, 1), 100);
    assert_eq!(header(&f, 212).status, PoStatus::Closed);

    let po_before = header(&f, 212);
    let buyer_before = token_balance(&f, &f.buyer);
    let supplier_before = token_balance(&f, &f.supplier);
    let contract_before = token_balance(&f, &f.contract);

    let result = f.client().mock_all_auths().try_fund_po(&212);

    assert_eq!(result, Err(Ok(PoError::InvalidState)));
    assert_eq!(header(&f, 212), po_before);
    assert_eq!(token_balance(&f, &f.buyer), buyer_before);
    assert_eq!(token_balance(&f, &f.supplier), supplier_before);
    assert_eq!(token_balance(&f, &f.contract), contract_before);
}

#[test]
fn get_line_remaining_value_tracks_settlement_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 220);

    assert_eq!(f.client().get_line_remaining_value(&220, &1), 60);
    assert_eq!(f.client().get_line_remaining_value(&220, &2), 40);

    let partial = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4,
        },
    ];
    authorized_submit(&f, 220, 1, &partial);
    assert_eq!(authorized_settle(&f, 220, 1), 24);
    assert_eq!(f.client().get_line_remaining_value(&220, &1), 36);

    let remainder = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6,
        },
    ];
    authorized_submit(&f, 220, 2, &remainder);
    assert_eq!(authorized_settle(&f, 220, 2), 36);
    assert_eq!(f.client().get_line_remaining_value(&220, &1), 0);

    assert_eq!(
        f.client().try_get_line_remaining_value(&999, &1),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_line_remaining_value(&220, &999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn get_po_remaining_value_tracks_lifecycle_states_and_not_found() {
    let f = fixture();

    let lines = valid_lines(&f.env);
    authorized_create(&f, 221, &lines);
    assert_eq!(f.client().get_po_remaining_value(&221), 0);
    authorized_accept(&f, 221);
    assert_eq!(f.client().get_po_remaining_value(&221), 0);

    StellarAssetClient::new(&f.env, &f.token)
        .mock_all_auths()
        .mint(&f.buyer, &100);
    f.client().mock_all_auths().fund_po(&221);
    assert_eq!(f.client().get_po_remaining_value(&221), 100);

    let partial = valid_receipt(&f);
    authorized_submit(&f, 221, 1, &partial);
    assert_eq!(authorized_settle(&f, 221, 1), 56);
    assert_eq!(f.client().get_po_remaining_value(&221), 44);

    funded_flagship(&f, 222);
    authorized_cancel(&f, 222);
    assert_eq!(f.client().get_po_remaining_value(&222), 0);

    funded_flagship(&f, 223);
    let full_receipt = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 223, 1, &full_receipt);
    assert_eq!(authorized_settle(&f, 223, 1), 100);
    assert_eq!(header(&f, 223).status, PoStatus::Closed);
    assert_eq!(f.client().get_po_remaining_value(&223), 0);

    assert_eq!(
        f.client().try_get_po_remaining_value(&999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn get_funded_value_tracks_lifecycle_states_and_not_found() {
    let f = fixture();

    let lines = valid_lines(&f.env);
    authorized_create(&f, 217, &lines);
    assert_eq!(f.client().get_funded_value(&217), 0);
    assert_eq!(header(&f, 217).status, PoStatus::Draft);

    authorized_accept(&f, 217);
    assert_eq!(f.client().get_funded_value(&217), 0);
    assert_eq!(header(&f, 217).status, PoStatus::Accepted);

    StellarAssetClient::new(&f.env, &f.token)
        .mock_all_auths()
        .mint(&f.buyer, &100);
    f.client().mock_all_auths().fund_po(&217);
    assert_eq!(f.client().get_funded_value(&217), 100);

    let partial = valid_receipt(&f);
    authorized_submit(&f, 217, 1, &partial);
    assert_eq!(authorized_settle(&f, 217, 1), 56);
    assert_eq!(header(&f, 217).status, PoStatus::Funded);
    assert_eq!(f.client().get_funded_value(&217), 100);

    funded_flagship(&f, 218);
    let full_receipt = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 218, 1, &full_receipt);
    assert_eq!(authorized_settle(&f, 218, 1), 100);
    assert_eq!(header(&f, 218).status, PoStatus::Closed);
    assert_eq!(f.client().get_funded_value(&218), 100);

    funded_flagship(&f, 219);
    authorized_cancel(&f, 219);
    assert_eq!(header(&f, 219).status, PoStatus::Cancelled);
    assert_eq!(f.client().get_funded_value(&219), 100);

    assert_eq!(
        f.client().try_get_funded_value(&999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn cancelled_po_rejects_new_receipt_submission() {
    let f = fixture();
    funded_flagship(&f, 213);
    let partial = valid_receipt(&f);
    authorized_submit(&f, 213, 1, &partial);
    assert_eq!(authorized_settle(&f, 213, 1), 56);
    authorized_cancel(&f, 213);
    assert_eq!(header(&f, 213).status, PoStatus::Cancelled);

    let new_quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 1,
        },
    ];
    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "submit_receipt",
        args: (213_u64, 2_u64, new_quantities.clone()).into_val(&f.env),
        sub_invokes: &[],
    };

    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.supplier,
            invoke: &invoke,
        }])
        .try_submit_receipt(&213, &2, &new_quantities);

    assert_eq!(result, Err(Ok(PoError::InvalidState)));
    assert_eq!(
        f.client().try_get_receipt(&213, &2),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        f.client().try_get_receipt_line(&213, &2, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(header(&f, 213).status, PoStatus::Cancelled);
}

#[test]
fn settled_receipt_cannot_be_rejected() {
    let f = fixture();
    funded_flagship(&f, 214);
    let quantities = valid_receipt(&f);
    authorized_submit(&f, 214, 1, &quantities);
    assert_eq!(authorized_settle(&f, 214, 1), 56);
    let settled = f.client().get_receipt(&214, &1);
    assert_eq!(settled.status, ReceiptStatus::Settled);

    let invoke = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (214_u64, 1_u64).into_val(&f.env),
        sub_invokes: &[],
    };

    let result = f
        .client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &invoke,
        }])
        .try_reject_receipt(&214, &1);

    assert_eq!(result, Err(Ok(PoError::InvalidReceiptState)));
    assert_eq!(f.client().get_receipt(&214, &1), settled);
}

#[test]
fn receipt_value_for_nonexistent_receipt_returns_not_found() {
    let f = fixture();
    create_and_accept(&f, 300, &valid_lines(&f.env));
    let po_before = header(&f, 300);
    let balances_before = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );

    assert_eq!(
        f.client().try_receipt_value(&300, &404),
        Err(Ok(PoError::ReceiptNotFound)),
        "unknown receipt 404 must be NotFound before funding"
    );
    assert_eq!(header(&f, 300), po_before);
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract),
        ),
        balances_before,
        "pre-funding lookup must not mutate PO or balances"
    );

    StellarAssetClient::new(&f.env, &f.token)
        .mock_all_auths()
        .mint(&f.buyer, &100);
    f.client().mock_all_auths().fund_po(&300);

    let funded_po = header(&f, 300);
    let funded_balances = (
        token_balance(&f, &f.buyer),
        token_balance(&f, &f.supplier),
        token_balance(&f, &f.contract),
    );
    assert_eq!(
        f.client().try_receipt_value(&300, &404),
        Err(Ok(PoError::ReceiptNotFound)),
        "unknown receipt 404 must be NotFound after funding"
    );
    assert_eq!(header(&f, 300), funded_po);
    assert_eq!(
        (
            token_balance(&f, &f.buyer),
            token_balance(&f, &f.supplier),
            token_balance(&f, &f.contract),
        ),
        funded_balances,
        "funded lookup must not mutate PO status or balances"
    );
}

#[test]
fn duplicate_line_in_receipt_input_is_rejected() {
    let f = fixture();
    funded_flagship(&f, 215);
    let duplicate = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 3,
        },
    ];

    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&215, &1, &duplicate);

    assert_eq!(
        result,
        Err(Ok(PoError::DuplicateReceiptLine)),
        "duplicate line IDs in one receipt must be rejected"
    );
    assert!(
        f.client().try_get_receipt(&215, &1).is_err(),
        "duplicate submission must not persist a receipt"
    );
    assert!(
        f.client().try_get_receipt_line(&215, &1, &1).is_err(),
        "duplicate submission must not persist receipt lines"
    );
    assert_eq!(f.client().get_line(&215, &1).accepted_quantity, 0);
    assert_eq!(f.client().get_line(&215, &2).accepted_quantity, 0);

    let valid = valid_receipt(&f);
    authorized_submit(&f, 215, 1, &valid);
    assert_eq!(
        f.client().get_receipt(&215, &1).receipt_id,
        1,
        "failed duplicate submission must leave receipt ID 1 available"
    );
}

#[test]
fn unordered_line_ids_are_accepted_during_creation() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 5,
            ordered_quantity: 3,
            unit_price: 7,
        },
        LineInput {
            line_id: 2,
            ordered_quantity: 4,
            unit_price: 11,
        },
        LineInput {
            line_id: 8,
            ordered_quantity: 2,
            unit_price: 13,
        },
    ];

    authorized_create(&f, 18, &lines);

    let po = header(&f, 18);
    assert_eq!(po.po_id, 18);

    let line_5 = f.client().get_line(&18, &5);
    assert_eq!(line_5.ordered_quantity, 3);
    assert_eq!(line_5.unit_price, 7);

    let line_2 = f.client().get_line(&18, &2);
    assert_eq!(line_2.ordered_quantity, 4);
    assert_eq!(line_2.unit_price, 11);

    let line_8 = f.client().get_line(&18, &8);
    assert_eq!(line_8.ordered_quantity, 2);
    assert_eq!(line_8.unit_price, 13);

    let independent_total = 3 * 7 + 4 * 11 + 2 * 13;
    assert_eq!(independent_total, 91);
    assert_eq!(po.total_value, independent_total);
}

#[test]
fn reject_receipt_missing_receipt_and_unknown_po_leave_state_unchanged() {
    let f = fixture();
    let token_client = TokenClient::new(&f.env, &f.token);

    funded_flagship(&f, 240);
    let receipt = valid_receipt(&f);
    authorized_submit(&f, 240, 1, &receipt);

    let header_before = header(&f, 240);
    let line_1_before = f.client().get_line(&240, &1);
    let line_2_before = f.client().get_line(&240, &2);
    let receipt_before = f.client().get_receipt(&240, &1);
    let buyer_balance_before = token_client.balance(&f.buyer);
    let supplier_balance_before = token_client.balance(&f.supplier);
    let contract_balance_before = token_client.balance(&f.contract);

    // Missing receipt on existing PO
    let missing_receipt_res = f.client().mock_all_auths().try_reject_receipt(&240, &999);
    assert_eq!(missing_receipt_res, Err(Ok(PoError::ReceiptNotFound)));

    // Receipt ID 0 on existing PO
    let zero_receipt_res = f.client().mock_all_auths().try_reject_receipt(&240, &0);
    assert_eq!(zero_receipt_res, Err(Ok(PoError::ReceiptNotFound)));

    // Unknown PO and receipt
    let unknown_po_res = f.client().mock_all_auths().try_reject_receipt(&999, &1);
    assert_eq!(unknown_po_res, Err(Ok(PoError::ReceiptNotFound)));

    assert_eq!(header(&f, 240), header_before);
    assert_eq!(f.client().get_line(&240, &1), line_1_before);
    assert_eq!(f.client().get_line(&240, &2), line_2_before);
    assert_eq!(f.client().get_receipt(&240, &1), receipt_before);
    assert_eq!(token_client.balance(&f.buyer), buyer_balance_before);
    assert_eq!(token_client.balance(&f.supplier), supplier_balance_before);
    assert_eq!(token_client.balance(&f.contract), contract_balance_before);
}

#[test]
fn get_receipt_line_count_returns_counts_across_states_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 241);

    let single_line = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];
    let multi_line = valid_receipt(&f);

    // Submitted single-line receipt
    authorized_submit(&f, 241, 1, &single_line);
    assert_eq!(
        f.client().get_receipt_status(&241, &1),
        ReceiptStatus::Submitted
    );
    assert_eq!(f.client().get_receipt_line_count(&241, &1), 1);

    // Submitted multi-line receipt -> Rejected
    authorized_submit(&f, 241, 2, &multi_line);
    assert_eq!(f.client().get_receipt_line_count(&241, &2), 2);
    f.client().mock_all_auths().reject_receipt(&241, &2);
    assert_eq!(
        f.client().get_receipt_status(&241, &2),
        ReceiptStatus::Rejected
    );
    assert_eq!(f.client().get_receipt_line_count(&241, &2), 2);

    // Submitted multi-line receipt -> Settled
    authorized_submit(&f, 241, 3, &multi_line);
    authorized_settle(&f, 241, 3);
    assert_eq!(
        f.client().get_receipt_status(&241, &3),
        ReceiptStatus::Settled
    );
    assert_eq!(f.client().get_receipt_line_count(&241, &3), 2);

    // Single-line receipt -> Settled
    authorized_settle(&f, 241, 1);
    assert_eq!(
        f.client().get_receipt_status(&241, &1),
        ReceiptStatus::Settled
    );
    assert_eq!(f.client().get_receipt_line_count(&241, &1), 1);

    // Unknown receipt_id on existing PO and unknown po_id
    assert_eq!(
        f.client().try_get_receipt_line_count(&241, &999),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        f.client().try_get_receipt_line_count(&999, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}

#[test]
fn is_line_fulfilled_tracks_settlement_progress_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 242);

    // Before any settlement
    assert!(!f.client().is_line_fulfilled(&242, &1));
    assert!(!f.client().is_line_fulfilled(&242, &2));

    // Partial settlement on both lines (line 1: 6/10, line 2: 3/8)
    let partial = valid_receipt(&f);
    authorized_submit(&f, 242, 1, &partial);
    authorized_settle(&f, 242, 1);
    assert!(!f.client().is_line_fulfilled(&242, &1));
    assert!(!f.client().is_line_fulfilled(&242, &2));

    // Full settlement on line 1 (10/10) while line 2 remains partially fulfilled (4/8)
    let finish_line_1 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 1,
        },
    ];
    authorized_submit(&f, 242, 2, &finish_line_1);
    authorized_settle(&f, 242, 2);
    assert!(f.client().is_line_fulfilled(&242, &1));
    assert!(!f.client().is_line_fulfilled(&242, &2));

    // Unknown po_id or line_id
    assert_eq!(
        f.client().try_is_line_fulfilled(&999, &1),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_is_line_fulfilled(&242, &999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn get_line_total_value_matches_lines_sum_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 243);

    // valid_lines: line 1 (10 * 6 = 60), line 2 (8 * 5 = 40), PO total = 100
    let line_1_val = f.client().get_line_total_value(&243, &1);
    let line_2_val = f.client().get_line_total_value(&243, &2);
    assert_eq!(line_1_val, 60);
    assert_eq!(line_2_val, 40);
    assert_eq!(line_1_val + line_2_val, f.client().get_po_total_value(&243));

    // Remains unchanged after settlement
    let receipt = valid_receipt(&f);
    authorized_submit(&f, 243, 1, &receipt);
    authorized_settle(&f, 243, 1);
    assert_eq!(f.client().get_line_total_value(&243, &1), 60);
    assert_eq!(f.client().get_line_total_value(&243, &2), 40);

    // Missing po_id or line_id
    assert_eq!(
        f.client().try_get_line_total_value(&999, &1),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_line_total_value(&243, &999),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn submit_receipt_zero_quantity_rejected() {
    let f = fixture();
    funded_flagship(&f, 244);

    let quantities = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 0,
        },
    ];
    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&244, &1, &quantities);

    assert_eq!(result, Err(Ok(PoError::InvalidReceipt)));
}

#[test]
fn remaining_line_quantity_tracks_full_partial_and_unknown_queries() {
    let f = fixture();
    funded_flagship(&f, 249);

    assert_eq!(f.client().get_remaining_line_quantity(&249, &1), 10);
    assert_eq!(f.client().get_remaining_line_quantity(&249, &2), 8);

    let submitted = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];
    authorized_submit(&f, 249, 1, &submitted);
    assert_eq!(f.client().get_remaining_line_quantity(&249, &1), 10);

    let reject = MockAuthInvoke {
        contract: &f.contract,
        fn_name: "reject_receipt",
        args: (249u64, 1u64).into_val(&f.env),
        sub_invokes: &[],
    };
    f.client()
        .mock_auths(&[MockAuth {
            address: &f.buyer,
            invoke: &reject,
        }])
        .reject_receipt(&249, &1);
    assert_eq!(f.client().get_remaining_line_quantity(&249, &1), 10);

    let partial = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 3,
        },
    ];
    authorized_submit(&f, 249, 2, &partial);
    authorized_settle(&f, 249, 2);
    assert_eq!(f.client().get_remaining_line_quantity(&249, &1), 7);

    let full = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 7,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 249, 3, &full);
    authorized_settle(&f, 249, 3);
    assert_eq!(f.client().get_remaining_line_quantity(&249, &1), 0);
    assert_eq!(f.client().get_remaining_line_quantity(&249, &2), 0);
    assert_eq!(header(&f, 249).status, PoStatus::Closed);

    assert_eq!(
        f.client().try_get_remaining_line_quantity(&999, &1),
        Err(Ok(PoError::NotFound))
    );
    assert_eq!(
        f.client().try_get_remaining_line_quantity(&249, &99),
        Err(Ok(PoError::NotFound))
    );
}

#[test]
fn three_stage_partial_deliveries_settle_order() {
    let f = fixture();
    let lines = soroban_sdk::vec![
        &f.env,
        LineInput {
            line_id: 1,
            ordered_quantity: 10,
            unit_price: 6,
        },
        LineInput {
            line_id: 2,
            ordered_quantity: 10,
            unit_price: 4,
        },
    ];
    create_funded_po(&f, 250, &lines);

    // Stage 1: 20% delivery (2 of 10 on each line)
    let stage1 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 2,
        },
    ];
    authorized_submit(&f, 250, 1, &stage1);
    authorized_settle(&f, 250, 1);

    let po_after_1 = header(&f, 250);
    assert_eq!(po_after_1.status, PoStatus::Funded);
    assert_eq!(po_after_1.paid_value, 20);
    assert_eq!(po_after_1.funded_value - po_after_1.paid_value, 80);
    assert_eq!(f.client().get_remaining_line_quantity(&250, &1), 8);
    assert_eq!(f.client().get_remaining_line_quantity(&250, &2), 8);

    // Stage 2: 30% delivery (3 of 10 on each line)
    let stage2 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 3,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 3,
        },
    ];
    authorized_submit(&f, 250, 2, &stage2);
    authorized_settle(&f, 250, 2);

    let po_after_2 = header(&f, 250);
    assert_eq!(po_after_2.status, PoStatus::Funded);
    assert_eq!(po_after_2.paid_value, 50);
    assert_eq!(po_after_2.funded_value - po_after_2.paid_value, 50);
    assert_eq!(f.client().get_remaining_line_quantity(&250, &1), 5);
    assert_eq!(f.client().get_remaining_line_quantity(&250, &2), 5);

    // Stage 3: 50% delivery (5 of 10 on each line) -> Settled
    let stage3 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 5,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 5,
        },
    ];
    authorized_submit(&f, 250, 3, &stage3);
    authorized_settle(&f, 250, 3);

    let po_after_3 = header(&f, 250);
    assert_eq!(po_after_3.status, PoStatus::Closed);
    assert_eq!(po_after_3.paid_value, po_after_3.total_value);
    assert_eq!(po_after_3.funded_value - po_after_3.paid_value, 0);
    assert_eq!(token_balance(&f, &f.contract), 0);
    assert_eq!(f.client().get_remaining_line_quantity(&250, &1), 0);
    assert_eq!(f.client().get_remaining_line_quantity(&250, &2), 0);
}

#[test]
fn submit_receipt_on_draft_po_fails() {
    let f = fixture();
    let lines = valid_lines(&f.env);
    authorized_create(&f, 251, &lines);
    assert_eq!(header(&f, 251).status, PoStatus::Draft);

    let quantities = valid_receipt(&f);
    let result = f
        .client()
        .mock_all_auths()
        .try_submit_receipt(&251, &1, &quantities);

    assert_eq!(result, Err(Ok(PoError::InvalidState)));
}

#[test]
fn cancel_settled_po_fails() {
    let f = fixture();
    funded_flagship(&f, 252);

    let full_delivery = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 8,
        },
    ];
    authorized_submit(&f, 252, 1, &full_delivery);
    authorized_settle(&f, 252, 1);
    assert_eq!(header(&f, 252).status, PoStatus::Closed);

    let result = f.client().mock_all_auths().try_cancel_po(&252);
    assert_eq!(result, Err(Ok(PoError::InvalidState)));
}

#[test]
fn cancel_po_nonexistent_returns_not_found() {
    let f = fixture();
    let result = f.client().mock_all_auths().try_cancel_po(&9999);
    assert_eq!(result, Err(Ok(PoError::NotFound)));
}

#[test]
fn fund_po_nonexistent_returns_not_found() {
    let f = fixture();
    let result = f.client().mock_all_auths().try_fund_po(&5555);
    assert_eq!(result, Err(Ok(PoError::NotFound)));
}

#[test]
fn is_receipt_settled_tracks_status_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 253);

    let partial = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];

    authorized_submit(&f, 253, 1, &partial);
    assert!(!f.client().is_receipt_settled(&253, &1));

    authorized_settle(&f, 253, 1);
    assert!(f.client().is_receipt_settled(&253, &1));

    authorized_submit(&f, 253, 2, &partial);
    f.client().mock_all_auths().reject_receipt(&253, &2);
    assert!(!f.client().is_receipt_settled(&253, &2));

    assert_eq!(
        f.client().try_is_receipt_settled(&253, &999),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        f.client().try_is_receipt_settled(&999, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}

#[test]
fn is_receipt_rejected_tracks_status_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 254);

    let partial = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];

    authorized_submit(&f, 254, 1, &partial);
    assert!(!f.client().is_receipt_rejected(&254, &1));

    authorized_settle(&f, 254, 1);
    assert!(!f.client().is_receipt_rejected(&254, &1));

    authorized_submit(&f, 254, 2, &partial);
    f.client().mock_all_auths().reject_receipt(&254, &2);
    assert!(f.client().is_receipt_rejected(&254, &2));

    assert_eq!(
        f.client().try_is_receipt_rejected(&254, &999),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        f.client().try_is_receipt_rejected(&999, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}

#[test]
fn get_receipt_line_quantity_returns_quantity_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 255);

    let quantities = valid_receipt(&f);
    authorized_submit(&f, 255, 1, &quantities);
    assert_eq!(f.client().get_receipt_line_quantity(&255, &1, &1), 6);
    assert_eq!(f.client().get_receipt_line_quantity(&255, &1, &2), 4);

    authorized_settle(&f, 255, 1);
    assert_eq!(f.client().get_receipt_line_quantity(&255, &1, &1), 6);
    assert_eq!(f.client().get_receipt_line_quantity(&255, &1, &2), 4);

    assert_eq!(
        f.client().try_get_receipt_line_quantity(&255, &1, &99),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        f.client().try_get_receipt_line_quantity(&255, &99, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
    assert_eq!(
        f.client().try_get_receipt_line_quantity(&999, &1, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}

#[test]
fn max_lines_po_settles_across_sparse_partial_receipts_to_closed() {
    let f = fixture();
    let lines = generate_n_lines(&f.env, MAX_LINES);
    create_funded_po(&f, 704, &lines);
    assert_eq!(header(&f, 704).line_count, MAX_LINES);
    assert_eq!(header(&f, 704).total_value, 400);

    let r1 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 4,
        },
        ReceiptQuantityInput {
            line_id: 3,
            quantity_delta: 6,
        },
        ReceiptQuantityInput {
            line_id: 5,
            quantity_delta: 10,
        },
    ];
    authorized_submit(&f, 704, 1, &r1);
    authorized_settle(&f, 704, 1);
    assert_eq!(header(&f, 704).status, PoStatus::Funded);

    let r2 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 5,
        },
        ReceiptQuantityInput {
            line_id: 4,
            quantity_delta: 10,
        },
        ReceiptQuantityInput {
            line_id: 6,
            quantity_delta: 3,
        },
        ReceiptQuantityInput {
            line_id: 8,
            quantity_delta: 7,
        },
    ];
    authorized_submit(&f, 704, 2, &r2);
    authorized_settle(&f, 704, 2);
    assert_eq!(header(&f, 704).status, PoStatus::Funded);

    let r3 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 6,
        },
        ReceiptQuantityInput {
            line_id: 2,
            quantity_delta: 5,
        },
        ReceiptQuantityInput {
            line_id: 7,
            quantity_delta: 4,
        },
    ];
    authorized_submit(&f, 704, 3, &r3);
    authorized_settle(&f, 704, 3);
    assert_eq!(header(&f, 704).status, PoStatus::Funded);

    let r4 = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 3,
            quantity_delta: 4,
        },
        ReceiptQuantityInput {
            line_id: 6,
            quantity_delta: 7,
        },
        ReceiptQuantityInput {
            line_id: 7,
            quantity_delta: 6,
        },
        ReceiptQuantityInput {
            line_id: 8,
            quantity_delta: 3,
        },
    ];
    authorized_submit(&f, 704, 4, &r4);
    authorized_settle(&f, 704, 4);

    assert_eq!(
        f.env.events().all().filter_by_contract(&f.contract),
        soroban_sdk::vec![
            &f.env,
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "receipt_settled").into_val(&f.env),
                    704_u64.into_val(&f.env),
                    4_u64.into_val(&f.env),
                ],
                100_i128.into_val(&f.env),
            ),
            (
                f.contract.clone(),
                soroban_sdk::vec![
                    &f.env,
                    Symbol::new(&f.env, "po_closed").into_val(&f.env),
                    704_u64.into_val(&f.env),
                ],
                (f.buyer.clone(), f.supplier.clone(), 400_i128).into_val(&f.env),
            ),
        ]
    );

    let closed = header(&f, 704);
    assert_eq!(closed.status, PoStatus::Closed);
    assert_eq!(closed.paid_value, 400);

    assert_po_conservation(&f, 704);
}



#[test]
fn is_receipt_submitted_tracks_all_receipt_states_and_not_found() {
    let f = fixture();
    funded_flagship(&f, 260);

    let partial = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];

    // Submitted receipt.
    authorized_submit(&f, 260, 1, &partial);

    assert!(f.client().is_receipt_submitted(&260, &1));

    // Settled receipt.
    authorized_submit(&f, 260, 2, &partial);
    authorized_settle(&f, 260, 2);

    assert!(!f.client().is_receipt_submitted(&260, &2));

    // Rejected receipt.
    authorized_submit(&f, 260, 3, &partial);
    f.client().mock_all_auths().reject_receipt(&260, &3);

    assert!(!f.client().is_receipt_submitted(&260, &3));

    // Missing receipt on an existing PO.
    assert_eq!(
        f.client().try_is_receipt_submitted(&260, &999),
        Err(Ok(PoError::ReceiptNotFound))
    );

    // Receipt belonging to an unknown PO.
    assert_eq!(
        f.client().try_is_receipt_submitted(&999, &1),
        Err(Ok(PoError::ReceiptNotFound))
    );
}


#[test]
fn receipt_exists_tracks_receipt_lifecycle_and_po_scoping() {
    let f = fixture();

    funded_flagship(&f, 270);
    funded_flagship(&f, 271);

    let partial = soroban_sdk::vec![
        &f.env,
        ReceiptQuantityInput {
            line_id: 1,
            quantity_delta: 2,
        },
    ];

    // Register receipt 1 under PO 270.
    authorized_submit(&f, 270, 1, &partial);

    assert!(f.client().receipt_exists(&270, &1));

    // The same receipt ID must not exist under another PO.
    assert!(!f.client().receipt_exists(&271, &1));

    // Rejected receipts must remain registered.
    authorized_submit(&f, 270, 2, &partial);
    f.client().mock_all_auths().reject_receipt(&270, &2);

    assert!(f.client().receipt_exists(&270, &2));

    // Settled receipts must also remain registered.
    authorized_submit(&f, 270, 3, &partial);
    authorized_settle(&f, 270, 3);

    assert!(f.client().receipt_exists(&270, &3));

    // Unknown receipt.
    assert!(!f.client().receipt_exists(&270, &999));

    // Unknown PO.
    assert!(!f.client().receipt_exists(&999, &1));
}
