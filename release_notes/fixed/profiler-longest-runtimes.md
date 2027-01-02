gpui: List each task once under "Tasks that ran the longest" in the profiler's
task statistics. Previously, a long-lived task that was polled repeatedly
could take every place in the list.
