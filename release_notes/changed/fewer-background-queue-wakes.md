gpui: Spawning or waking many background tasks at once takes less CPU time on
Linux and FreeBSD. Every one of them made a system call to wake a worker, even
while all workers were busy. Now one worker is woken at a time, and it wakes
the next if there is more to do.
