#include "canopus_module_entry.h"

static uint32_t screen = 99;
static uint32_t sequence;
static int32_t timer = -1, subscription = -1;
static void changed(const struct canopus_context_v1 *ctx, const char *topic,
                    const void *data, uint32_t len, void *opaque) {
    (void)ctx; (void)topic; (void)opaque;
    if (len == 1 && data) screen = *(const uint8_t *)data;
}
static void tick(const struct canopus_context_v1 *ctx, int32_t id, void *opaque) {
    (void)opaque;
    if (id != timer || sequence >= 120) return;
    uint32_t row[] = {++sequence, ctx->time->monotonic_ms(ctx), screen,
                      (uint32_t)ctx->display->is_screen_on(ctx)};
    int fd = ctx->fs->open(ctx,"ticks.bin",CANOPUS_FS_CREATE|CANOPUS_FS_WRITE|CANOPUS_FS_APPEND);
    int ok = fd >= 0 && ctx->fs->write(ctx,fd,row,sizeof(row)) == sizeof(row) && ctx->fs->sync(ctx,fd) == 0;
    if (fd >= 0 && ctx->fs->close(ctx,fd)) ok = 0;
    if (!ok || sequence >= 120) ctx->time->timer_stop(ctx,id);
}
static int32_t noop(const struct canopus_context_v1 *ctx) { (void)ctx; return 0; }
static int32_t query(struct canopus_status_writer_v1 *w) { (void)w; return 0; }
static int32_t stop(const struct canopus_context_v1 *ctx) {
    if (timer >= 0) {
        ctx->time->timer_stop(ctx, timer);
        ctx->time->timer_destroy(ctx, timer);
        timer = -1;
    }
    if (subscription >= 0) {
        ctx->bus->unsubscribe(ctx, subscription);
        subscription = -1;
    }
    return 0;
}
static int32_t activate(const struct canopus_context_v1 *ctx) {
    if (!canopus_services_has(ctx, CANOPUS_SVC_TIME, 2) || !canopus_services_has(ctx, CANOPUS_SVC_FS, 1)
        || !canopus_services_has(ctx, CANOPUS_SVC_DISPLAY, 1) || !canopus_services_has(ctx, CANOPUS_SVC_BUS, 1)
        || !ctx->time || !ctx->fs || !ctx->display || !ctx->bus) return -1;
    if (timer >= 0) return 0;
    sequence = 0;
    screen = 99;
    subscription = ctx->bus->subscribe(ctx, CANOPUS_BUS_TOPIC_SCREEN, changed, 0);
    if (subscription < 0) return -2;
    timer = ctx->time->timer_create(ctx, 1000, 1, tick, 0);
    if (timer < 0 || ctx->time->timer_set_background(ctx, timer, 1) || ctx->time->timer_start(ctx, timer)) {
        stop(ctx);
        return -3;
    }
    return 0;
}
static const struct canopus_module_descriptor_v1 descriptor = {
    sizeof(struct canopus_module_descriptor_v1), CANOPUS_ABI_MAJOR, CANOPUS_ABI_MINOR, 0,
    "timer179", "1.0.0", "timer-probe", "portable-thumbv8m", noop, activate, stop, stop, query, 0, 0
};
CANOPUS_MODULE_ENTRY(descriptor)
