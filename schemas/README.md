# ProcureSettle JSON schemas

The schemas describe JSON payloads used with the `PoSettlement` contract.

## Schemas

- [`line-input.schema.json`](line-input.schema.json) is an array of `LineInput`
  objects. It accepts between 1 and `MAX_LINES` (8) entries. Each `line_id` and
  `ordered_quantity` must be a 1-indexed positive integer, and `unit_price`
  must be a positive token-base-unit integer.
- [`receipt-input.schema.json`](receipt-input.schema.json) is a receipt object
  containing a positive 1-indexed `receipt_id` and 1 to 8 `quantities`.
  Each quantity has a positive 1-indexed `line_id` and positive
  `quantity_delta`.

`LineInput` and `ReceiptQuantityInput` are defined in
`contracts/po-settlement/src/lib.rs`.

## Examples

The [`examples/`](examples/) directory contains valid and invalid payload
samples for offline tooling and contract use.

## Usage

Calculate a receipt payout:

```sh
python3 scripts/calc-receipt-value.py \
  --po-file schemas/examples/valid-po.json \
  --receipt-file schemas/examples/valid-receipt.json
```

Generate mock purchase-order JSON:

```sh
python3 scripts/generate-mock-po.py --output po.json
```

See [`docs/DATA-SCHEMAS.md`](../docs/DATA-SCHEMAS.md) for the complete
contract data-model documentation.
