"""Assertions for the frozen extension status v1 shape."""

import json
from pathlib import Path


STATUS_SCHEMA = json.loads(
    (
        Path(__file__).resolve().parents[1]
        / "crates/molds-contract/schemas/extension-status.json"
    ).read_text()
)


def assert_status(value, expected_health=None):
    compatibility_schema = STATUS_SCHEMA["properties"]["compatibility"]
    residue_schema = STATUS_SCHEMA["properties"]["residue"]["items"]
    assert isinstance(value, dict)
    assert STATUS_SCHEMA["additionalProperties"] is False
    assert set(value) == set(STATUS_SCHEMA["required"])
    assert value["health"] in STATUS_SCHEMA["properties"]["health"]["enum"]
    if expected_health is not None:
        assert value["health"] == expected_health
    assert isinstance(value["version"], str) and value["version"]

    compatibility = value["compatibility"]
    assert isinstance(compatibility, dict)
    assert compatibility_schema["additionalProperties"] is False
    assert set(compatibility) == set(compatibility_schema["required"])
    assert isinstance(compatibility["core"], str) and compatibility["core"]
    assert isinstance(compatibility["compatible"], bool)

    assert isinstance(value["residue"], list)
    for item in value["residue"]:
        assert isinstance(item, dict)
        assert residue_schema["additionalProperties"] is False
        assert set(item) == set(residue_schema["required"])
        assert isinstance(item["kind"], str) and item["kind"]
        assert isinstance(item["name"], str) and item["name"]
        assert isinstance(item["present"], bool)
