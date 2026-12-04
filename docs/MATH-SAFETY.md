# Checked arithmetic for settlement amounts

ProcureSettle stores unit prices, order totals, funded amounts, payouts and
refunds as signed 128-bit integers (`i128`) in the settlement token's
smallest unit. Quantities are whole units stored as unsigned 64-bit integers
(`u64`). Convert prices to base units at the client boundary before
constructing a transaction. [Token decimals](DECIMALS.md)

An order's total is the sum of each ordered quantity multiplied by its
unit price. Each quantity fits in `i128`, but the product or sum can
exceed `i128::MAX` (2¹²⁷ − 1). The following excerpt from `create_po`
checks both operations before any purchase order records are written.

```rust
let quantity = i128::from(line.ordered_quantity);
let line_value = quantity
    .checked_mul(line.unit_price)
    .ok_or(PoError::ArithmeticOverflow)?;
total_value = total_value
    .checked_add(line_value)
    .ok_or(PoError::ArithmeticOverflow)?;
```

For example, two units priced at `i128::MAX` overflow in multiplication.
Two lines with one unit each priced at `i128::MAX` fit individually and
overflow during addition. Both inputs return the contract error
`ArithmeticOverflow` (code 7). Checked operations let clients receive that
specific error when arithmetic fails and prevent invalid totals from
reaching storage or a token transfer.

Settlement uses the same checked multiplication and addition for the
receipt's quantity deltas. It then adds the payout to `paid_value` with
`checked_add` and checks that the new paid value fits within the funded
amount. An excessive amount that still fits in `i128` returns
`SettlementExceedsFunded`. Mutual cancellation uses `checked_sub` to
compute `funded_value - paid_value - refunded_value` before accounting for
the refund. A failed outgoing token transfer rolls back the associated
accounting writes under Soroban transaction atomicity.

The host suite covers overflow at both order creation boundaries, the
maximum reachable receipt payout, and rollback on transfer failure.
Run `cargo test --workspace --locked` from the repository root.

- [Contract implementation](../contracts/po-settlement/src/lib.rs)
- [Contract error reference](ERRORS.md)
