#include "overrides.h"

#ifndef RECOMP_PAGE_TABLES
/* the bytes compared eight at a time, volatile like recomp.h's own loads: no wider, which the
   host's fault handler counts on, and no call to the C library's memcmp, which Android's
   loader leaves unresolved */
typedef uint64_t __attribute__((aligned(1), may_alias)) guest64;

static int32_t compare(const uint8_t *a, const uint8_t *b, uint32_t size) {
    uint32_t i = 0;
    while (i + 8 <= size && *(const volatile guest64 *)(a + i) == *(const volatile guest64 *)(b + i))
        i += 8;
    for (; i < size; i++) {
        uint8_t x = load8(a + i), y = load8(b + i);
        if (x != y)
            return (int32_t)x - (int32_t)y;
    }
    return 0;
}
#endif

/* the runtime's memcmp (a, b, size), Thumb, done natively: the difference
   of the first bytes that differ, as the title's own gives it */
RECOMP_OVERRIDE(0x00102A67) {
    uint32_t a = ctx->r[0], b = ctx->r[1], size = ctx->r[2];
    int32_t result = 0;
    /* movs r3, r0; orrs r3, r1 as decoded, else another version of the
       title, which runs as it is */
    if (mem_read32(ctx, 0x00102A64) >> 16 != 0x0003u || mem_read32(ctx, 0x00102A68) != 0xB510430Bu) {
        TAIL_CALL(RECOMP_ORIGINAL(0x00102A67));
    }
#ifndef RECOMP_PAGE_TABLES
    result = compare(READ_VIEW(ctx) + a, READ_VIEW(ctx) + b, size);
#else
    for (uint32_t i = 0; i < size; i++) {
        uint8_t x = mem_read8(ctx, a + i), y = mem_read8(ctx, b + i);
        if (x != y) {
            result = (int32_t)x - (int32_t)y;
            break;
        }
    }
#endif
    ctx->r[0] = (uint32_t)result;
    RETURN_TO(ctx->r[14]);
}
