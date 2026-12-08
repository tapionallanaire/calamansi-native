#include "overrides.h"

/* a copy of the library's own, which Android's loader needs: a call to
   the C library's memcpy is left unresolved there and the whole library
   with it. eight bytes a step, kept a loop rather than made a memcpy call */
#ifdef __clang__
__attribute__((no_builtin("memcpy")))
#else
__attribute__((optimize("no-tree-loop-distribute-patterns")))
#endif
static void copy(uint8_t *dst, const uint8_t *src, uint32_t size) {
    for (; size >= 8; size -= 8, dst += 8, src += 8) {
        uint64_t word;
        __builtin_memcpy(&word, src, 8);
        __builtin_memcpy(dst, &word, 8);
    }
    for (; size; size--)
        *dst++ = *src++;
}

/* RVCT __aeabi_memcpy at 0x002F6A98 (used on every draw to copy PICA200
   command list packets into the active ring). Leaves r0 = dst + size and
   r1 = src + size. Overlapping copies fall back to the original code. */
RECOMP_OVERRIDE(0x002F6A98) {
    uint32_t dst = ctx->r[0], src = ctx->r[1], size = ctx->r[2];
    if (dst - src < size || src - dst < size) {
        TAIL_CALL(RECOMP_ORIGINAL(0x002F6A98));
    }
#ifdef RECOMP_FASTMEM
    copy(RECOMP_VIEW(ctx) + dst, RECOMP_VIEW(ctx) + src, size);
#else
    for (uint32_t i = 0; i < size; i++)
        mem_write8(ctx, dst + i, mem_read8(ctx, src + i));
#endif
    ctx->r[0] = dst + size;
    ctx->r[1] = src + size;
    RETURN_TO(ctx->r[14]);
}
