/* Sun and Moon 1.2: written by tools/pokemon_native60.py from titles/00040000001B5000/overrides/cartridge-0/start_skip.c, which is the one to edit. */
#include <stdlib.h>
#include "overrides.h"

/* Ultra Sun and Ultra Moon USA rev0. The Sun and Moon variant changes
 * the player layout and input-manager address at these declarations. */
enum {
    UI_DEVICE_MANAGER_PTR = 0x00675C30,
    PLAYER_PAUSED = 0x478,
    PLAYER_SEEK_TARGET = 0x5E8,
    PLAYER_UPDATE_SUSPENDED = 0x600,
    START_TRIGGER = 0x1000,
    END_TRANSITION_TICKS = 60,
};

static int start_triggered(Context *ctx) {
    /* gfl2 GetUiDeviceManager(), GetButton(0), then IsTrigger(Start, 0). */
    const uint32_t manager = mem_read32(ctx, UI_DEVICE_MANAGER_PTR);
    const uint32_t button = manager ? mem_read32(ctx, manager + 0x24) : 0;
    if (!button) return 0;

    const uint32_t triggers = !mem_read8(ctx, button + 0x1C)
        ? mem_read32(ctx, button + 0x34)
        : mem_read32(ctx, button + (mem_read8(ctx, button + 0x1D) ? 0x30 : 0x44));
    return triggers && (mem_read32(ctx, triggers + 4) & START_TRIGGER);
}

static void request_start_skip(Context *ctx, uint32_t player) {
    if (mem_read32(ctx, player + 4) != 2 ||
        mem_read8(ctx, player + PLAYER_UPDATE_SUSPENDED) ||
        mem_read8(ctx, player + PLAYER_PAUSED) || mem_read8(ctx, player + 0x4A0) ||
        mem_read32(ctx, player + PLAYER_SEEK_TARGET) != UINT32_MAX || !start_triggered(ctx)) {
        return;
    }

    const char *option = getenv("GEN7_START_SKIP");
    if (!option || option[0] != '1' || option[1] != '\0') return;

    /* The Object CRO's SeqFile constructor caches SESD header +0x0C in
     * script +0x10. Leave the terminal commands to ordinary playback. */
    const uint32_t sequence = mem_read32(ctx, player + 0xB4);
    const uint32_t script = sequence ? mem_read32(ctx, sequence + 8) : 0;
    if (!script) return;

    const uint32_t end_tick = mem_read32(ctx, script + 0x10);
    if (end_tick <= END_TRANSITION_TICKS || end_tick > INT32_MAX) return;

    const uint32_t target = end_tick - END_TRANSITION_TICKS;
    if (mem_read32(ctx, player + 0x18) >= target) return;

    /* Queue the native mode-2 seek with zero fade and acknowledge its
     * trigger. The seek shifts the elapsed-time origin, so the terminal
     * playback uses that clock while the stream's sample position is unchanged. */
    mem_write8(ctx, player + 0x88, 0);
    mem_write32(ctx, player + PLAYER_SEEK_TARGET, target);
    mem_write32(ctx, player + PLAYER_SEEK_TARGET + 8, 0);
    mem_write32(ctx, player + PLAYER_SEEK_TARGET + 12, 0);
    mem_write8(ctx, player + PLAYER_SEEK_TARGET + 5, 1);
    mem_write8(ctx, player + 0x494, 1);
}

RECOMP_OVERRIDE_IN(SequencePlayer, 0x5928) {
    request_start_skip(ctx, ctx->r[0]);
    TAIL_CALL(RECOMP_ORIGINAL_IN(SequencePlayer, 0x5928));
}
