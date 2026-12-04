# Correct a disputed delivery receipt

A buyer can reject a submitted receipt while keeping the funded purchase order
open for corrected or later deliveries. Keep inspection notes and invoice
correspondence off-chain. The contract records the receipt status and line
quantities, and calculates payouts from the original purchase order prices.

## Example

Purchase order 42 is `Funded`. Line 7 orders 10 units at 6 token base units
each, so the escrow holds 60. The supplier reports 6 units, but the buyer
inspects the delivery and confirms only 4.

| Step | Who acts | Contract call | Expected result |
| --- | --- | --- | --- |
| 1. Submit the delivery | Supplier | `submit_receipt(42, 1, [{line_id: 7, quantity_delta: 6}])` | Receipt 1 is `Submitted`. The line still has 10 units remaining. |
| 2. Reject after inspection | Buyer | `reject_receipt(42, 1)` | Receipt 1 is `Rejected`. Paid value stays at 0 and the 60 base units remain in escrow. |
| 3. Submit the correction | Supplier | `submit_receipt(42, 2, [{line_id: 7, quantity_delta: 4}])` | Receipt 2 is `Submitted`. The original receipt remains available for audit. |
| 4. Verify and settle | Buyer | Preview with `receipt_value(42, 2)`, then call `accept_receipt_and_settle(42, 2)`. | Receipt 2 is `Settled`. The supplier receives 24 base units. The order remains `Funded` with 6 units left and 36 base units still in escrow. |

Use a new receipt ID for the correction. Receipt 1's ID remains consumed for
purchase order 42. A preview reflects current accepted quantities, so another
settlement can affect whether a pending receipt still fits. Check
`get_receipt_status(42, 2)` and `get_remaining_line_quantity(42, 7)` to verify
the final state.

If the dispute is discovered after settlement, handle the paid amount outside
this receipt flow. `reject_receipt` applies to `Submitted` receipts, and
[mutual cancellation](CANCELLATION.md) can return only the unpaid escrow.
