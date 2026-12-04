# Authorization for purchase orders and receipts

ProcureSettle uses Soroban's `Address::require_auth()` to bind each
state-changing call to the party responsible for it. Creation checks the
buyer address supplied with the order. Later calls use the addresses saved
on that order. [Soroban authorization](https://developers.stellar.org/docs/learn/fundamentals/contract-development/authorization)

| Contract call | Required authorization | What the party approves |
| --- | --- | --- |
| `create_po` | Buyer | The initial supplier, settlement token, line items and prices. |
| `accept_po` | Supplier | The recorded terms of the draft order. |
| `fund_po` | Buyer | Funding the order, including the nested token transfer from the buyer to escrow. |
| `submit_receipt` | Supplier | A receipt ID and the quantities asserted for its lines. |
| `reject_receipt` | Buyer | Rejection of a submitted receipt. |
| `accept_receipt_and_settle` | Buyer | Acceptance and payment of the selected receipt. The contract transfers the payout from escrow. |
| `cancel_po` | Buyer and supplier | Cancellation and any refund of the unpaid escrow. Both authorize the same call. |

Getters and `receipt_value` require no party authorization. To prepare a
state-changing transaction, simulate the intended call and use its
authorization entries for the final invocation. In particular, preserve
the token transfer sub-invocation when collecting authorization for
`fund_po`. The [state machine](STATE-MACHINE.md) lists the state
requirements that also apply to each call.

## Testing caller permissions

Use `mock_auths` with `MockAuth` and `MockAuthInvoke` to name the address,
contract, function, arguments and any nested calls expected for an
authorization. The `authorized_create` and `authorized_accept` helpers show
the basic pattern. For funding, use the transfer arguments in
[`fund_po`](../contracts/po-settlement/src/lib.rs) to build the nested mock
invocation.

Keep `mock_all_auths()` for fixture setup or tests about state and accounting.
For a negative authorization test, supply only the wrong party's
authorization and check both the failed invocation and the unchanged
business state. The repository does this in
`buyer_cannot_substitute_for_supplier_acceptance`. For joint cancellation,
`cancellation_requires_buyer_and_supplier_authorization` tests each party
alone, and `authorized_cancel` shows both parties authorizing one invocation.
SDK mocks check which authorization the contract requests. The local ledger
proofs exercise transaction signing and submission.

- [Authorization test fixtures](../contracts/po-settlement/src/test.rs)
- [Ledger proof scripts](PROOFS.md)
