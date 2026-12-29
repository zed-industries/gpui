gpui: `LEAK_BACKTRACE`, `GPUI_MEASUREMENTS` and `GPUI_RUN_UNTIL_PARKED_LOG` now
treat any value except an empty one, `0` and `false` as on. `LEAK_BACKTRACE=0`
and `LEAK_BACKTRACE=false` used to turn backtraces on.
