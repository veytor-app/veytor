"""Measurement only: lets `ats-load --only` go on after the paced pass, so that one run also has the
pass without a pause and the one with one session. The product code is not changed."""
import pathlib
import sys

path = pathlib.Path(sys.argv[1])
source = path.read_text()
stop = """        if options.only.is_some() {
            // No pass without a pause ran"""
if source.count(stop) != 1:
    sys.exit(f"{path}: the stop after the paced pass is not where it was")
path.write_text(source.replace(stop, stop.replace("options.only.is_some()", "false")))
