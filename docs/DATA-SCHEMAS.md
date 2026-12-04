# Purchase order and receipt input schemas

Pass `LineInput` entries to `create_po` in its `lines` argument and
`ReceiptQuantityInput` entries to `submit_receipt` in its `quantities`
argument. Both arguments are arrays. The purchase order ID and receipt ID
are separate invocation arguments.

## `LineInput`

| Field | Soroban type | Accepted range and rules |
| --- | --- | --- |
| `line_id` | `u32` | 1 to 4,294,967,295. Unique within the purchase order. IDs may be sparse and supplied in any order. |
| `ordered_quantity` | `u64` | 1 to 18,446,744,073,709,551,615 whole units. |
| `unit_price` | `i128` | 1 to 170,141,183,460,469,231,731,687,303,715,884,105,727 token base units per whole unit. Both each line's product and the sum of all line values must fit in `i128`. |

Supply 1 to 8 entries. This `--lines` JSON argument for Stellar CLI
places an order worth 80 token base units (`10 × 6 + 4 × 5`).

```json
[
  {"line_id": 1, "ordered_quantity": 10, "unit_price": "6"},
  {"line_id": 7, "ordered_quantity": 4, "unit_price": "5"}
]
```

## `ReceiptQuantityInput`

| Field | Soroban type | Accepted range and rules |
| --- | --- | --- |
| `line_id` | `u32` | 1 to 4,294,967,295. Must identify an existing line on this purchase order and appear at most once per receipt. |
| `quantity_delta` | `u64` | 1 to 18,446,744,073,709,551,615 whole units, capped by the line's remaining quantity. |

Supply at least one entry and at most the number of lines in the funded
purchase order. Omit lines with zero delivery. The remaining quantity is
`ordered_quantity - accepted_quantity`. Submitted receipts leave it
unchanged until settlement, which checks it again.

This `--quantities` JSON argument reports a partial delivery worth 28 token
base units at the prices above.

```json
[
  {"line_id": 1, "quantity_delta": 3},
  {"line_id": 7, "quantity_delta": 2}
]
```

Use decimal strings for CLI `i128` fields. For JavaScript clients, use
exact integers for `u64` quantities and `i128` prices when preparing
contract values. A JavaScript `Number` can lose precision above
`Number.MAX_SAFE_INTEGER`.

The repository's [line schema](../schemas/line-input.schema.json) and
[receipt schema](../schemas/receipt-input.schema.json) use JSON integers
for data-file validation. The contract also checks constraints that need
current purchase order state, including remaining quantities and receipt ID
uniqueness. See [token decimals](DECIMALS.md) for converting prices to base
units and the [CLI walkthrough](CLI-WALKTHROUGH.md) for invoking the contract.
