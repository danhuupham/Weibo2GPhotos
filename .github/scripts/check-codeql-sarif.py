#!/usr/bin/env python3
"""Check the complete local CodeQL report, before GitHub truncation or triage."""

import argparse
from collections import defaultdict
from decimal import Decimal, InvalidOperation
import json
from pathlib import Path


def array(value):
    if not isinstance(value, list):
        raise ValueError("expected a SARIF array")
    return value


def score(rule):
    properties = rule.get("properties", {})
    if "security-severity" not in properties:
        # Most quality rules deliberately have no security score. Never
        # silently classify an unscored security finding as informational.
        tags = array(properties.get("tags", []))
        if not tags or any(tag == "security" or tag.startswith("external/cwe/") for tag in tags):
            raise ValueError(f"missing security severity for {rule['id']}")
        return 0
    value = Decimal(str(properties["security-severity"]))
    if not value.is_finite() or not 0 <= value <= 10:
        raise ValueError(f"invalid security severity for {rule['id']}")
    return value


def check(report, language):
    if report["version"] != "2.1.0" or len(array(report["runs"])) != 1:
        raise ValueError("expected a single CodeQL SARIF 2.1.0 run")
    run = report["runs"][0]
    tool = run["tool"]
    driver = tool["driver"]
    if driver["name"] not in {"CodeQL", "CodeQL command-line toolchain"}:
        raise ValueError("not a CodeQL analysis")
    for invocation in array(run.get("invocations", [])):
        if invocation["executionSuccessful"] is not True:
            raise ValueError("CodeQL invocation failed")

    # The pinned action groups rules by query pack (tool.extensions); the
    # original flat CLI format stores them on the driver. Indices are local to
    # the owning component, never indices into the flattened list of all rules.
    catalog = defaultdict(list)
    for group, component in enumerate([driver, *array(tool.get("extensions", []))], start=-1):
        for index, rule in enumerate(array(component.get("rules", []))):
            catalog[rule["id"]].append((group, component, index, rule))
    if not any(key.startswith(f"{language}/") and "security-severity" in rule.get("properties", {})
               and rule.get("defaultConfiguration", {}).get("enabled", True) is True
               for key, entries in catalog.items() for _, _, _, rule in entries):
        raise ValueError(f"no enabled {language} security rules in the report")

    blocking = []
    for result in array(run["results"]):
        ref = result.get("rule", {})
        group = ref.get("toolComponent", {})
        rule_id = ref.get("id", result.get("ruleId"))
        if not isinstance(rule_id, str) or result.get("ruleId", rule_id) != rule_id:
            raise ValueError("missing or contradictory CodeQL result rule ID")
        matches = [
            rule for pack, component, index, rule in catalog.get(rule_id, [])
            if all(key not in group or group[key] == expected for key, expected in
                   (("index", pack), ("guid", component.get("guid")), ("name", component["name"])))
            and ref.get("guid", rule.get("guid")) == rule.get("guid")
            and ref.get("index", index) == index and result.get("ruleIndex", index) == index
        ]
        if len(matches) != 1:
            raise ValueError(f"unresolved or ambiguous CodeQL result: {rule_id}")
        if score(matches[0]) >= 7:
            blocking.append(rule_id)
    if blocking:
        raise ValueError(f"{len(blocking)} High/Critical result(s): {', '.join(sorted(set(blocking)))}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("language", choices=("rust", "cpp", "actions"))
    args = parser.parse_args()
    try:
        with (args.directory / f"{args.language}.sarif").open(encoding="utf-8") as source:
            check(json.load(source), args.language)
    except (OSError, TypeError, KeyError, ValueError, AttributeError, InvalidOperation) as error:
        raise SystemExit(f"CodeQL release check failed: {error}") from None
    print(f"CodeQL {args.language}: no High/Critical findings in this report.")


if __name__ == "__main__":
    main()
