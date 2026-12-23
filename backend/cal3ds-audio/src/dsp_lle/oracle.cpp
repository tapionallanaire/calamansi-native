// SPDX-License-Identifier: GPL-3.0-or-later
// Writes oracle.txt: what the peripherals of the C++ Teakra do with random accesses to their registers, as one hash per
// seed. tests.rs makes the same accesses and compares. Not part of the build. To run it again:
//
//   clang++ -std=c++20 -O2 -I<teakra>/src -I<teakra>/include -I<teakra>/include/teakra/impl oracle.cpp
//       <teakra>/src/{ahbm,apbp,btdmp,dma,memory_interface,mmio,timer,processor}.cpp -o oracle
//   ./oracle oracle.txt > /dev/null
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <functional>
#include <memory>
#include <mutex>
#include <queue>
#include <string>
#include <bitset>
#include <atomic>
#include <vector>

#define private public
#include "teakra.cpp"
#undef private

using TeakraImpl = Teakra::Teakra::Impl;
using namespace Teakra;

struct Rng {
    u64 state;
    u64 next() {
        u64 z = state += 0x9E3779B97F4A7C15;
        z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9;
        z = (z ^ (z >> 27)) * 0x94D049BB133111EB;
        return z ^ (z >> 31);
    }
    u64 below(u64 n) {
        return next() % n;
    }
};
struct Hash {
    u64 state = 0;
    void add(u64 v) {
        state = (state ^ v) * 0x100000001B3;
        state ^= state >> 32;
    }
};

// Registers that do something. Others come from the whole range.
static const u16 KNOWN[] = {
    0x01A, 0x020, 0x022, 0x024, 0x026, 0x028, 0x02A, 0x02C, 0x030, 0x032, 0x034, 0x036, 0x038, 0x03A, 0x0C0, 0x0C2,
    0x0C4, 0x0C6, 0x0C8, 0x0CA, 0x0CC, 0x0CE, 0x0D0, 0x0D2, 0x0D4, 0x0D6, 0x0D8, 0x0E0, 0x0E2, 0x0E4, 0x0E6, 0x0E8,
    0x0EA, 0x0EC, 0x0EE, 0x0F0, 0x0F2, 0x10E, 0x110, 0x112, 0x114, 0x116, 0x11A, 0x11E, 0x184, 0x18C, 0x1BE, 0x1C0,
    0x1C8, 0x1D8, 0x1DA, 0x1DC, 0x1DE, 0x200, 0x202, 0x204, 0x206, 0x208, 0x20A, 0x20C, 0x212, 0x214, 0x22A, 0x22C,
    0x24E, 0x250, 0x252, 0x254, 0x2A2, 0x2BE, 0x2C2, 0x2C6, 0x2C6, 0x2C6, 0x2CA, 0x322, 0x33E, 0x342, 0x346, 0x346,
    0x34A};
// Sound and timers, for the runs in between
static const u16 TIMED[] = {0x020, 0x024, 0x026, 0x022, 0x030, 0x034, 0x036, 0x032, 0x2BE, 0x2C6, 0x33E, 0x346};

static constexpr u32 FCRAM = 0x20000000;
static constexpr u32 FCRAM_WINDOW = 0x20000;

static u64 RunSeed(u64 seed) {
    Rng rng{seed};
    Hash hash;
    std::vector<u8> fcram(FCRAM_WINDOW);
    auto impl = std::make_unique<TeakraImpl>(nullptr);
    // Not initialized in the C++
    impl->icu.vector_low = impl->icu.vector_high = impl->icu.vector_context_switch = {};
    impl->Reset();

    u32 lines = 0;
    u64 vectored = ~0ull;
    impl->icu.SetInterruptHandler([&](u32 i) { lines |= 1 << i; },
                                  [&](u32 address, bool context) { vectored = address | (u64)context << 32; });
    impl->btdmp[0].SetAudioCallback([&](std::array<std::int16_t, 2> s) { hash.add((u16)s[0] | (u32)(u16)s[1] << 16); });
    auto read = [&]<typename T>(u32 a, T) {
        T v{};
        if (a - FCRAM < FCRAM_WINDOW - 4)
            std::memcpy(&v, &fcram[a - FCRAM], sizeof(T));
        return v;
    };
    // A write after half a burst of reads goes to address 0.
    auto write = [&](u32 a, auto v) {
        if (a - FCRAM < FCRAM_WINDOW - 4)
            std::memcpy(&fcram[a - FCRAM], &v, sizeof(v));
    };
    impl->ahbm.SetExternalMemoryCallback([&](u32 a) { return read(a, u8{}); }, [&](u32 a, u8 v) { write(a, v); },
                                         [&](u32 a) { return read(a, u16{}); }, [&](u32 a, u16 v) { write(a, v); },
                                         [&](u32 a) { return read(a, u32{}); }, [&](u32 a, u32 v) { write(a, v); });

    auto& mem = impl->memory_interface;
    for (u32 i = 0; i < 0x4000; ++i)
        mem.ProgramWrite(0x20000 + i, (u16)rng.next());
    for (u32 i = 0; i < 0x4000; ++i)
        fcram[i] = (u8)rng.next();
    mem.ProgramWrite(8, 0x5770); // brr 0

    auto set = [&](u16 address, u16 value) {
        if (address == 0x020 || address == 0x030)
            value &= 0xFFEC; // the C++ ends at other scales and modes
        else if (address == 0x024 || address == 0x034)
            value &= rng.below(2) ? 0xFFFF : 0x001F;
        else if (address == 0x026 || address == 0x036)
            value &= rng.below(4) ? 0 : 1;
        else if (address == 0x10E || address == 0x110 || address == 0x112)
            value &= 1;
        else if (address == 0x1BE)
            value &= 7;
        else if (address == 0x1DE)
            value &= 0x3FFF;
        else if (address == 0x2BE || address == 0x33E)
            value = value % 4 != 0;
        else if (address == 0x2CA || address == 0x34A)
            value = 0;
        mem.MMIOWrite(address, value);
    };

    for (int op = 0; op < 600; ++op) {
        switch (rng.below(10)) {
        case 0:
        case 1: {
            u16 address = KNOWN[rng.below(std::size(KNOWN))];
            set(address, (u16)rng.next());
            break;
        }
        case 2: {
            u16 address = (u16)rng.below(0x800);
            set(address, (u16)rng.next());
            break;
        }
        case 3: {
            u16 address = TIMED[rng.below(std::size(TIMED))];
            set(address, (u16)rng.next());
            break;
        }
        case 4:
            hash.add(mem.MMIORead(KNOWN[rng.below(std::size(KNOWN))]));
            break;
        case 5:
            hash.add(mem.MMIORead((u16)rng.below(0x800)));
            break;
        case 6: {
            // Data memory, through the pages
            u16 address = (u16)rng.below(0x10000), value = (u16)rng.next();
            bool store = rng.below(2);
            if (impl->miu.InMMIO(address))
                break;
            if (store)
                mem.DataWrite(address, value);
            else
                hash.add(mem.DataRead(address));
            break;
        }
        case 7: {
            // The other processor
            u16 i = (u16)rng.below(3), value = (u16)rng.next();
            switch (rng.below(3)) {
            case 0:
                impl->apbp_from_cpu.SendData(i, value);
                break;
            case 1:
                hash.add(impl->apbp_from_dsp.IsDataReady(i));
                hash.add(impl->apbp_from_dsp.RecvData(i));
                break;
            case 2:
                impl->apbp_from_cpu.SetSemaphore(value);
                break;
            }
            break;
        }
        case 8: {
            // A DMA. Spaces and addresses have to go together.
            u16 channel = (u16)rng.below(8);
            mem.MMIOWrite(0x1BE, channel);
            for (u16 i = 0; i < 3; ++i) {
                u16 bus = (u16)(0x0E2 + i * 6);
                mem.MMIOWrite(bus, (u16)rng.next());
                mem.MMIOWrite(bus + 4, (u16)(rng.next() & rng.next()));
            }
            bool out[2];
            for (u16 side = 0; side < 2; ++side) {
                out[side] = rng.below(2);
                mem.MMIOWrite(0x1C0 + side * 4, (u16)rng.below(0x3800));
                mem.MMIOWrite(0x1C2 + side * 4, out[side] ? 0x2000 : 0);
            }
            for (u16 i = 0; i < 3; ++i)
                mem.MMIOWrite(0x1C8 + i * 2, (u16)rng.below(6));
            for (u16 i = 0; i < 6; ++i)
                mem.MMIOWrite(0x1CE + i * 2, (u16)rng.below(12));
            mem.MMIOWrite(0x1DA, (u16)((rng.next() & 0xFF00) | (out[0] ? 7 : 0) | (out[1] ? 0x70 : 0)));
            mem.MMIOWrite(0x1DE, 0x40C0);
            break;
        }
        case 9:
            // Idle, or a loop of nine instructions
            mem.ProgramWrite(0, rng.below(2) ? 0x57F0 : 0);
            impl->processor.Run((unsigned)rng.below(rng.below(4) ? 100 : 30000));
            break;
        }
        hash.add(lines);
        hash.add(vectored);
        lines = 0;
        vectored = ~0ull;
    }
    for (u16 i = 0; i < 0x800; ++i)
        hash.add(mem.MMIORead(i));
    for (u32 i = 0; i < 0x40000; ++i)
        hash.add(mem.ProgramRead(i));
    for (u8 b : fcram)
        hash.add(b);
    return hash.state;
}

int main(int, char** argv) {
    std::FILE* out = std::fopen(argv[1], "wb");
    for (u64 seed = 0; seed < 200; ++seed)
        std::fprintf(out, "%016llx\n", (unsigned long long)RunSeed(seed));
    std::fclose(out);
}
