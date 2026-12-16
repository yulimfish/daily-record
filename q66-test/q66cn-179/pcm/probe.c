/* Isolated Mirage only. Four fixed-size WAV files of deterministic PCM. */
#include "canopus_module_entry.h"
#define DATA (262144u - 44u)
#define TOTAL (4u * DATA)
static const uint32_t header[] = {
    0x46464952, DATA + 36, 0x45564157, 0x20746d66, 16, 0x00010001,
    16000, 32000, 0x00100002, 0x61746164, DATA
};
static uint16_t samples[1024];
static int fd = -1;
static int32_t active_timer = -1;
static uint32_t origin, written, count, records[180][4];

static int put(const struct canopus_context_v1 *c, const void *p, uint32_t n) {
    while (n) {
        int k = c->fs->write(c, fd, p, n);
        if (k <= 0 || (uint32_t)k > n) return -1;
        p = (const uint8_t *)p + k;
        n -= (uint32_t)k;
    }
    return 0;
}

static int drain(const struct canopus_context_v1 *c, uint32_t goal) {
    while (written < goal) {
        uint32_t pos = written % DATA;
        if (!pos) {
            fd = c->fs->open(c, "open.tmp", CANOPUS_FS_CREATE | CANOPUS_FS_WRITE);
            if (fd < 0 || put(c, header, sizeof(header))) return -1;
        }
        uint32_t n = goal - written;
        if (n > sizeof(samples)) n = sizeof(samples);
        if (n > DATA - pos) n = DATA - pos;
        for (uint32_t i = 0; i < n / 2; ++i) samples[i] = (uint16_t)(written / 2 + i);
        if (put(c, samples, n)) return -2;
        written += n;
        if (pos + n == DATA) {
            char name[] = "0.wav";
            name[0] += written / DATA - 1;
            int rc = c->fs->sync(c, fd);
            int close_rc = c->fs->close(c, fd);
            fd = -1;
            if (rc || close_rc || c->fs->rename(c, "open.tmp", name)) return -3;
        }
    }
    return 0;
}

static void tick(const struct canopus_context_v1 *c, int32_t timer, void *unused) {
    (void)unused;
    if (timer != active_timer || count >= 180) return;
    uint32_t elapsed = c->time->monotonic_ms(c) - origin;
    uint32_t goal = elapsed >= (TOTAL + 31) / 32 ? TOTAL : elapsed * 32;
    uint32_t *row = records[count++];
    row[0] = elapsed;
    row[1] = c->display->is_screen_on(c);
    int rc = goal - written > 32000 ? -4 : drain(c, goal);
    row[2] = written;
    row[3] = c->time->monotonic_ms(c) - origin;
    if (rc || written == TOTAL || count == 180) {
        c->time->timer_stop(c, timer);
        if (fd >= 0) {
            c->fs->close(c, fd);
            fd = -1;
        }
        if (!rc && written != TOTAL) rc = -5;
        int32_t size = (int32_t)(count * sizeof(records[0]));
        if (c->fs->write_all(c, "trace.bin", records, size) != size && !rc) rc = -6;
        c->fs->write_all(c, "rc.bin", &rc, sizeof(rc));
    }
}
static int32_t stop(const struct canopus_context_v1 *c) {
    if (active_timer >= 0) {
        c->time->timer_stop(c, active_timer);
        c->time->timer_destroy(c, active_timer);
        active_timer = -1;
    }
    if (fd >= 0) {
        c->fs->close(c, fd);
        fd = -1;
    }
    return 0;
}
static int32_t start(const struct canopus_context_v1 *c) {
    if (!canopus_services_has(c, CANOPUS_SVC_TIME, 2) || !canopus_services_has(c, CANOPUS_SVC_FS, 1)
        || !canopus_services_has(c, CANOPUS_SVC_DISPLAY, 1) || !c->time || !c->fs || !c->display) return -1;
    if (active_timer >= 0) return 0;
    if (c->fs->exists(c, "open.tmp") || c->fs->exists(c, "0.wav") || c->fs->exists(c, "1.wav")
        || c->fs->exists(c, "2.wav") || c->fs->exists(c, "3.wav")) return -2;
    written = count = 0;
    active_timer = c->time->timer_create(c, 250, 1, tick, 0);
    origin = c->time->monotonic_ms(c);
    if (active_timer < 0 || c->time->timer_set_background(c, active_timer, 1) || c->time->timer_start(c, active_timer)) {
        stop(c);
        return -3;
    }
    return 0;
}
static int32_t noop(const struct canopus_context_v1 *c) { (void)c; return 0; }
static int32_t query(struct canopus_status_writer_v1 *w) { (void)w; return 0; }
static const struct canopus_module_descriptor_v1 descriptor = {
    sizeof(struct canopus_module_descriptor_v1), CANOPUS_ABI_MAJOR, CANOPUS_ABI_MINOR, 0,
    "pcm179", "1.0.0", "synthetic-pcm", "portable-thumbv8m", noop, start, stop, stop, query, 0, 0
};
CANOPUS_MODULE_ENTRY(descriptor)
