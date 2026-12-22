"""Unit `rf-delta-device-regression`: checks the Rust backend on a handheld.

    python tools/backend_device.py rules      which work rules each game used, against the table of the C++ emulator
    python tools/backend_device.py census     thresholds and switches of the policies, from the sources
    python tools/backend_device.py trace      Perfetto or simpleperf run of a title, with a summary

Ports tools/device, tools/android-profiling and the census scripts of azahar-rf. Needs a device that nobody else
holds.
"""

import sys

if __name__ == "__main__":
    print(__doc__)
    sys.exit(NotImplementedError("rf-delta-device-regression").__repr__())
