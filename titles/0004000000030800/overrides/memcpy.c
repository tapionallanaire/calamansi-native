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

/* the runtime's memcpy, (destination, source, size), done natively: the
   game's hottest function in a race. it leaves the destination and the
   source past what it copied, the rest its callers don't count on.
   regions that overlap go through the game's own, whose 32-byte blocks
   a native copy doesn't repeat */
RECOMP_OVERRIDE(0x0010EE08) {
    uint32_t dst = ctx->r[0], src = ctx->r[1], size = ctx->r[2];
    if (dst - src < size || src - dst < size) {
        TAIL_CALL(RECOMP_ORIGINAL(0x0010EE08));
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
