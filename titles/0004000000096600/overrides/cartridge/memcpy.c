#include "overrides.h"

#ifndef RECOMP_PAGE_TABLES
/* eight bytes an access, volatile like recomp.h's own: the compiler makes it no wider,
   which the host's fault handler counts on, and no call to the C library's memcpy, which
   Android's loader leaves unresolved */
typedef uint64_t __attribute__((aligned(1), may_alias)) guest64;

static void copy(uint8_t *dst, const uint8_t *src, uint32_t size) {
    for (; size >= 8; size -= 8, dst += 8, src += 8)
        *(volatile guest64 *)dst = *(const volatile guest64 *)src;
    for (; size; size--)
        store8(dst++, load8(src++));
}
#endif

/* RVCT __aeabi_memcpy at 0x002F6A98 (used on every draw to copy PICA200
   command list packets into the active ring). Leaves r0 = dst + size and
   r1 = src + size. Overlapping copies fall back to the original code. */
RECOMP_OVERRIDE(0x002F6A98) {
    uint32_t dst = ctx->r[0], src = ctx->r[1], size = ctx->r[2];
    if (dst - src < size || src - dst < size) {
        TAIL_CALL(RECOMP_ORIGINAL(0x002F6A98));
    }
#ifndef RECOMP_PAGE_TABLES
    copy(WRITE_VIEW(ctx) + dst, READ_VIEW(ctx) + src, size);
#else
    for (uint32_t i = 0; i < size; i++)
        mem_write8(ctx, dst + i, mem_read8(ctx, src + i));
#endif
    ctx->r[0] = dst + size;
    ctx->r[1] = src + size;
    RETURN_TO(ctx->r[14]);
}
