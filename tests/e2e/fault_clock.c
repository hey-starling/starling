/* macOS test-only interposer. Offset CLOCK_REALTIME inside one disposable daemon.
 * A control file holds the offset in seconds. Monotonic time is never changed. */
#include <stdio.h>
#include <stdlib.h>
#include <sys/time.h>
#include <time.h>

static long long offset(void) {
    const char *path = getenv("FAULT_CLOCK_FILE");
    if (!path) return 0;
    FILE *f = fopen(path, "r");
    if (!f) return 0;
    long long seconds = 0;
    (void)fscanf(f, "%lld", &seconds);
    fclose(f);
    return seconds;
}

static int shifted_clock(clockid_t clock, struct timespec *tp) {
    int rc = clock_gettime(clock, tp);
    if (rc == 0 && clock == CLOCK_REALTIME) tp->tv_sec += offset();
    return rc;
}

static int shifted_timeval(struct timeval *tp, void *tz) {
    int rc = gettimeofday(tp, tz);
    if (rc == 0) tp->tv_sec += offset();
    return rc;
}

#define INTERPOSE(replacement, original) \
    __attribute__((used)) static struct { const void *replace; const void *replacee; } \
    interpose_##original __attribute__((section("__DATA,__interpose"))) = \
    { (const void *)(unsigned long)&replacement, (const void *)(unsigned long)&original }
INTERPOSE(shifted_clock, clock_gettime);
INTERPOSE(shifted_timeval, gettimeofday);
