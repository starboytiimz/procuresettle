# Index ProcureSettle events

Collect events from the deployed ProcureSettle contract ID on your target
network. An order ID is local to that deployment, so keep the network and
contract ID with each indexed record.

## Published events

Topics are ordered. Topic 0 is a Soroban `Symbol`, topic 1 is the
purchase order ID (`u64`), and receipt events also have a receipt ID
(`u64`) at topic 2. Amounts are `i128` values in token base units.

| Topic 0 | Topic 1 | Topic 2 | Data value |
| --- | --- | --- | --- |
| `po_created` | PO ID | Absent | Tuple of buyer address, supplier address, total amount |
| `po_funded` | PO ID | Absent | Tuple of buyer address, funded amount |
| `receipt_submitted` | PO ID | Receipt ID | Supplier address |
| `receipt_rejected` | PO ID | Receipt ID | Buyer address |
| `receipt_settled` | PO ID | Receipt ID | Payout amount |
| `po_refunded` | PO ID | Absent | Tuple of buyer address, refund amount |

The current contract defines no event for accepting an order or for
cancelling without a refund. A positive refund emits `po_refunded`.
Read `get_po` when you need the current status, including acceptance,
closure after final settlement, or cancellation. The event payloads omit
the token address and the line details. Read the PO or receipt records for
those fields. [Contract event reference](EVENTS.md)

## Ingest with Stellar RPC

Set `RPC_URL` to your Stellar RPC endpoint, `CONTRACT_ID` to the deployed
address and `START_LEDGER` to a ledger in the provider's retention window.
Query the first page with:

```sh
jq -n --arg id "$CONTRACT_ID" --argjson start "$START_LEDGER" '{
  jsonrpc: "2.0", id: 1, method: "getEvents",
  params: {
    startLedger: $start,
    filters: [{type: "contract", contractIds: [$id]}],
    pagination: {limit: 100}
  }
}' | curl -fsS -H 'Content-Type: application/json' --data-binary @- "$RPC_URL"
```

1. Use `getHealth` to check the oldest and latest available ledgers. Leave
   the topic filter out to ingest all six events. Check the response for a
   JSON-RPC error before processing its results.
2. Decode the base64 XDR in each event's `topic` array and `value` as
   Soroban `ScVal` values. Preserve full-width integers for IDs and amounts.
   Keep only events with `inSuccessfulContractCall` set to true.
3. Store events with a uniqueness constraint on network and event `id`.
   Commit each processed page and its cursor together. Resume using
   `pagination.cursor` with the same filters and omit the ledger range on
   cursor requests. Replayed pages can then be written safely.
4. Alert if your checkpoint falls behind the provider's retained history.
   Backfill the missing range from an archival data source before treating
   the index as complete. Apply the same topic and data decoding when using
   a hosted indexer that exposes Stellar contract events.

[Stellar RPC `getEvents` reference](https://developers.stellar.org/docs/data/apis/rpc/api-reference/methods/getEvents)
