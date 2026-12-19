#!/usr/bin/env python3
"""Offline checks for schemas/receipt-input.schema.json Draft 2020-12 compliance (issue #317)."""

from __future__ import annotations

import json
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCHEMA_PATH = ROOT / "schemas" / "receipt-input.schema.json"
VALID_RECEIPT_EXAMPLE = ROOT / "schemas" / "examples" / "valid-receipt.json"
EXAMPLE_RECEIPTS = (
    ROOT / "examples" / "receipt-partial.json",
    ROOT / "examples" / "receipt-full.json",
)
DRAFT_2020_12_URI = "https://json-schema.org/draft/2020-12/schema"


def _validate_receipt_against_schema(schema: dict, instance: dict) -> None:
    """Validate receipt payload against receipt-input.schema.json using stdlib rules."""
    assert isinstance(instance, dict)
    allowed = set(schema["properties"].keys())
    required = set(schema["required"])
    assert required.issubset(instance.keys()), f"Missing required keys: {required - set(instance)}"
    if schema.get("additionalProperties") is False:
        extra = set(instance.keys()) - allowed
        assert not extra, f"Unexpected keys: {extra}"

    receipt_id = instance["receipt_id"]
    assert isinstance(receipt_id, int) and not isinstance(receipt_id, bool)
    assert receipt_id >= schema["properties"]["receipt_id"]["minimum"]

    quantities_schema = schema["properties"]["quantities"]
    ref = quantities_schema["items"]["$ref"]
    assert ref == "#/$defs/receiptQuantityInput"
    item_schema = schema["$defs"]["receiptQuantityInput"]

    quantities = instance["quantities"]
    assert isinstance(quantities, list)
    assert quantities_schema["minItems"] <= len(quantities) <= quantities_schema["maxItems"]

    item_allowed = set(item_schema["properties"].keys())
    item_required = set(item_schema["required"])
    for item in quantities:
        assert isinstance(item, dict)
        assert item_required.issubset(item.keys())
        if item_schema.get("additionalProperties") is False:
            assert set(item.keys()).issubset(item_allowed)
        for field in ("line_id", "quantity_delta"):
            val = item[field]
            assert isinstance(val, int) and not isinstance(val, bool)
            assert val >= item_schema["properties"][field]["minimum"]


class ReceiptInputSchemaTests(unittest.TestCase):
    def setUp(self) -> None:
        self.schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))

    def test_declares_draft_2020_12_and_resolves_defs_ref(self) -> None:
        self.assertEqual(self.schema["$schema"], DRAFT_2020_12_URI)
        ref = self.schema["properties"]["quantities"]["items"]["$ref"]
        self.assertEqual(ref, "#/$defs/receiptQuantityInput")
        self.assertIn("receiptQuantityInput", self.schema["$defs"])

    def test_validates_schema_example_and_cli_examples(self) -> None:
        valid_receipt = json.loads(VALID_RECEIPT_EXAMPLE.read_text(encoding="utf-8"))
        _validate_receipt_against_schema(self.schema, valid_receipt)

        for path in EXAMPLE_RECEIPTS:
            with self.subTest(example=path.name):
                raw = json.loads(path.read_text(encoding="utf-8"))
                payload = {k: v for k, v in raw.items() if k in ("receipt_id", "quantities")}
                _validate_receipt_against_schema(self.schema, payload)

        try:
            import jsonschema
        except ImportError:
            return
        validator = jsonschema.Draft202012Validator(self.schema)
        jsonschema.Draft202012Validator.check_schema(self.schema)
        validator.validate(valid_receipt)


if __name__ == "__main__":
    unittest.main()
