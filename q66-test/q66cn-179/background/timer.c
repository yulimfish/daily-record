#include "canopus_module_entry.h"

static uint32_t screen = 99;
static uint32_t sequence;
static void changed(const struct canopus_context_v1 *ctx, const char *topic,
                    const void *data, uint32_t len, void *opaque) {
    (void)ctx; (void)topic; (void)opaque;
    if (len == 1 && data) screen = *(const uint8_t *)data;
}
static void tick(const struct canopus_context_v1 *ctx, int32_t id, void *opaque) {
    (void)opaque;
    uint32_t row[] = {++sequence, ctx->time->monotonic_ms(ctx), screen,
                      (uint32_t)ctx->display->is_screen_on(ctx)};
    int fd = ctx->fs->open(ctx,"ticks.bin",CANOPUS_FS_CREATE|CANOPUS_FS_WRITE|CANOPUS_FS_APPEND);
    int ok = fd >= 0 && ctx->fs->write(ctx,fd,row,sizeof(row)) == sizeof(row) && ctx->fs->sync(ctx,fd) == 0;
    if (fd >= 0 && ctx->fs->close(ctx,fd)) ok = 0;
    if (!ok || sequence >= 120) ctx->time->timer_stop(ctx,id);
}
static int32_t noop(const struct canopus_context_v1 *ctx) { (void)ctx; return 0; }
static int32_t query(struct canopus_status_writer_v1 *w) { (void)w; return 0; }
static int32_t activate(const struct canopus_context_v1 *ctx) {
    if (!canopus_services_has(ctx,CANOPUS_SVC_TIME,2) || !ctx->fs || !ctx->display || !ctx->bus) return -1;
    if (ctx->bus->subscribe(ctx,CANOPUS_BUS_TOPIC_SCREEN,changed,0)<0) return -2;
    int id=ctx->time->timer_create(ctx,1000,1,tick,0);
    if (id<0 || ctx->time->timer_set_background(ctx,id,1)) return -3;
    return ctx->time->timer_start(ctx,id);
}
static const struct canopus_module_descriptor_v1 descriptor = {
    sizeof(struct canopus_module_descriptor_v1), CANOPUS_ABI_MAJOR, CANOPUS_ABI_MINOR, 0,
    "timer179", "1.0.0", "timer-probe", "portable-thumbv8m", noop, activate, noop, noop, query, 0, 0
};
CANOPUS_MODULE_ENTRY(descriptor)
