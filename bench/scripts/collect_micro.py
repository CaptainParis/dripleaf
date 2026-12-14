#!/usr/bin/env python3
"""Collect Criterion point estimates (nanoseconds) into one JSON file.

usage: collect_micro.py CRITERION_DIR OUT_JSON BUILD TOOLCHAIN
"""
import json
import os
import sys

root, dest, build, tc = sys.argv[1:5]
res = {}
for dp, dn, fn in os.walk(root):
    if os.path.basename(dp) == "new" and "estimates.json" in fn:
        bench = json.load(open(os.path.join(dp, "benchmark.json")))
        est = json.load(open(os.path.join(dp, "estimates.json")))
        res[bench["full_id"]] = {
            "mean_ns": est["mean"]["point_estimate"],
            "mean_lo_ns": est["mean"]["confidence_interval"]["lower_bound"],
            "mean_hi_ns": est["mean"]["confidence_interval"]["upper_bound"],
            "median_ns": est["median"]["point_estimate"],
        }
json.dump({"build": build, "toolchain": tc, "benches": res}, open(dest, "w"), indent=1, sort_keys=True)
print("%s: %d benches -> %s" % (build, len(res), dest))
