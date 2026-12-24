#!/usr/bin/env python3
"""Check the disposable Studio window-size report without printing its contents."""

import json
import sys

size = json.load(sys.stdin)
assert isinstance(size, dict) and set(size) == {"width", "height"}
assert all(type(size[key]) in (int, float) and minimum <= size[key] <= 8192
           for key, minimum in (("width", 960), ("height", 560)))
assert (size["width"], size["height"]) != (1600, 900)
