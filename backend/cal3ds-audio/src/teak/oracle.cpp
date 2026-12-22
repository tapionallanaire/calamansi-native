// SPDX-License-Identifier: GPL-3.0-or-later
// Writes oracle.txt: what the C++ Teakra does with random states, as hashes. tests.rs makes the same
// states and compares. A line has the hash, the number of opcodes, the cases that the C++ refuses, and a
// name. Not part of the build. To run it again:
//
//   clang++ -std=c++20 -O2 -I<teakra>/src -I<teakra>/include/teakra/impl oracle.cpp -o oracle
//   ./oracle > oracle.txt
//
// "./oracle <opcode in hex> <case>" prints the state after one case instead, for the test `dump`.
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <map>
#include <vector>

#include "crash.h"
// What would end the program is a result here.
struct Fault {};
#undef ASSERT
#undef UNREACHABLE
#define ASSERT(e) ((e) ? (void)0 : throw Fault{})
#define UNREACHABLE() throw Fault{}

#define MemoryInterface RealMemoryInterface
#include "memory_interface.h"
#undef MemoryInterface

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

namespace Teakra {
// Every address has a random value until it is written. All accesses are hashed.
class MemoryInterface {
public:
    u64 seed = 0;
    Hash log;
    std::map<u32, u16> written;
    u16 Peek(u32 key) const {
        auto it = written.find(key);
        if (it != written.end())
            return it->second;
        u64 v = Rng{seed ^ key}.next();
        // Often small, or few return addresses would be valid.
        return v >> 62 == 0 ? v % 4 : (u16)v;
    }
    u16 ProgramRead(u32 address) {
        address &= 0x3FFFFF;
        log.add(address | 1ull << 32);
        return Peek(address);
    }
    void ProgramWrite(u32 address, u16 value) {
        log.add(address | (u64)value << 40 | 2ull << 32);
        written[address] = value;
    }
    u16 DataRead(u16 address) {
        log.add(address | 3ull << 32);
        return Peek(address | 0x80000000);
    }
    void DataWrite(u16 address, u16 value) {
        log.add(address | (u64)value << 40 | 4ull << 32);
        written[address | 0x80000000] = value;
    }
};
} // namespace Teakra

#define private public
#include "interpreter.h"
#undef private
using namespace Teakra;

// Kinds of register contents. 1 to 16 are numbers of bits.
enum { WORD = 17, ACC, LONG, PC, MODULUS, LOOPS, RARE, PAGE };

u64 Random(Rng& rng, int kind) {
    static const u64 edges[] = {0, 1, ~0ull, 0x7FFFFFFF, 0x80000000, 0xFFFFFFFF80000000, 0xFFFFFF8000000000, 0x7FFFFFFFFF, 0x8000, 0xFFFF, 0x7FFF8000};
    u64 how = rng.next();
    u64 v = rng.next();
    switch (kind) {
    case WORD:
        return how % 4 == 0 ? v % 4 : how % 4 == 1 ? 0xFFFF - v % 4 : v & 0xFFFF;
    case ACC:
        return how % 4 == 0 ? edges[v % 11] : SignExtend(v, how % 4 == 1 ? 40u : how % 4 == 2 ? 32u : 16u);
    case LONG:
        return how % 4 == 0 ? (u32)edges[v % 11] : (u32)v;
    case PC:
        return v & 0x3FFFF;
    case MODULUS:
        return how % 3 == 0 ? (1 << v % 10) - 1 : how % 3 == 1 ? v % 8 : v & 0x1FF;
    case LOOPS:
        return how % 2 ? v % 5 : 0;
    case RARE:
        return how % 8 == 0 ? v & 1 : 0;
    case PAGE:
        return how % 4 == 0 ? v & 15 : 0;
    default:
        return v & ((1 << kind) - 1);
    }
}

// All registers in the order of registers.rs, without those that are private shadows.
template <typename F>
void Visit(RegisterState& r, F f) {
    auto v = [&](auto& x, int kind) { x = (std::remove_reference_t<decltype(x)>)f(kind, (u64)x); };
    auto a = [&](auto& xs, int kind) {
        for (auto& x : xs)
            v(x, kind);
    };
    a(r.a, ACC), a(r.b, ACC), v(r.a1s, ACC), v(r.b1s, ACC);
    v(r.pc, PC), a(r.p, LONG);
    for (auto& s : r.bkrep_stack)
        v(s.start, PC), v(s.end, PC), v(s.lc, WORD);
    v(r.prpage, PAGE), v(r.cpc, 1), v(r.repc, WORD), v(r.repcs, WORD), v(r.rep, RARE), v(r.crep, 1);
    v(r.bcn, LOOPS), v(r.lp, 1), v(r.ccnta, 1), v(r.sv, WORD);
    for (u16* x : {&r.fz, &r.fm, &r.fn, &r.fv, &r.fe, &r.fc0, &r.fc1, &r.flm, &r.fvl, &r.fr})
        v(*x, 1);
    v(r.pcmhi, 2), v(r.sat, 1), v(r.sata, 1), v(r.hwm, 2), v(r.s, 1), a(r.ps, 2), v(r.page, 8);
    v(r.stp16, 1), v(r.cmd, 1), a(r.m, 1), a(r.br, RARE), a(r.im, 1), v(r.imv, 1), v(r.epi, RARE), v(r.epj, RARE);
    v(r.vtr0, WORD), v(r.vtr1, WORD), a(r.x, WORD), a(r.y, WORD), a(r.pe, 1), v(r.p0h_cbs, WORD);
    a(r.r, WORD), v(r.mixp, WORD), v(r.sp, WORD);
    v(r.stepi, 7), v(r.stepj, 7), v(r.modi, MODULUS), v(r.modj, MODULUS), v(r.stepi0, WORD), v(r.stepj0, WORD);
    v(r.r0b, WORD), v(r.r1b, WORD), v(r.r4b, WORD), v(r.r7b, WORD), v(r.stepib, 7), v(r.stepjb, 7);
    v(r.modib, MODULUS), v(r.modjb, MODULUS), v(r.stepi0b, WORD), v(r.stepj0b, WORD);
    for (int i = 0; i < 4; ++i)
        v(r.arrn[i], 3), v(r.arstep[i], 3), v(r.aroffset[i], 2);
    for (int i = 0; i < 4; ++i) {
        v(r.arprni[i], 2), v(r.arprnj[i], 2), v(r.arpstepi[i], 3), v(r.arpstepj[i], 3);
        v(r.arpoffseti[i], 2), v(r.arpoffsetj[i], 2);
    }
    a(r.ip, RARE), v(r.ipv, RARE), a(r.ic, 1), v(r.nimc, 1), v(r.ie, RARE);
    a(r.ou, 1), a(r.iu, 1), a(r.ext, WORD);
}

void Randomize(RegisterState& r, Rng& rng) {
    for (int half = 0; half < 2; ++half) {
        Visit(r, [&](int kind, u64) { return Random(rng, kind); });
        if (half == 0) {
            r.ShadowStore();
            r.ShadowSwap();
        }
    }
    r.lp = r.bcn != 0;
    if (r.lp && rng.below(4) == 0)
        r.bkrep_stack[r.bcn - 1].end = r.pc;
}

// The shadows come from a second look after exchanging them.
void AddState(Hash& hash, RegisterState r) {
    auto add = [&](int, u64 value) {
        hash.add(value);
        return value;
    };
    Visit(r, add);
    r.ShadowSwap();
    r.ShadowRestore();
    Visit(r, add);
}

struct Timer : CoreTiming::Callbacks {
    Interpreter* interpreter;
    u64 counter = 0, period = 0, line = 0;
    void Tick() override {
        if (counter != 0 && --counter == 0) {
            counter = period;
            if (line < 3)
                interpreter->SignalInterrupt((u32)line);
            else
                interpreter->SignalVectoredInterrupt(6, line == 4);
        }
    }
    u64 GetMaxSkip() const override {
        return counter != 0 ? counter - 1 : Infinity;
    }
    void Skip(u64 ticks) override {
        if (counter != 0)
            counter -= ticks;
    }
};

struct Machine {
    CoreTiming timing;
    MemoryInterface mem;
    RegisterState regs = RegisterState();
    Interpreter interpreter{timing, regs, mem};
};

void Reset(Machine& m, u64 seed) {
    m.regs = RegisterState();
    m.mem = {seed};
    m.interpreter.vinterrupt_pending = false;
    m.interpreter.vinterrupt_address = 0;
    m.interpreter.vinterrupt_context_switch = false;
    for (auto& p : m.interpreter.interrupt_pending)
        p = false;
}

u64 OneCase(Machine& m, u16 opcode, u32 number, bool print) {
    Rng rng{(u64)opcode << 32 | number};
    Reset(m, rng.next());
    Randomize(m.regs, rng);
    m.mem.written[m.regs.pc | m.regs.prpage << 18] = opcode;
    u64 signals = rng.next();
    if (signals % 4 == 0)
        m.interpreter.SignalInterrupt(signals / 4 % 3);
    if (signals / 16 % 4 == 0)
        m.interpreter.SignalVectoredInterrupt(signals / 64 % 0x40000, signals >> 40 & 1);
    try {
        m.interpreter.Run(1);
    } catch (Fault) {
        return 0xFA17;
    } catch (const UnimplementedException&) {
        return 0xFA17;
    }
    if (print) {
        Visit(m.regs, [](int, u64 value) {
            std::printf("%llx\n", (unsigned long long)value);
            return value;
        });
        std::printf("log %llx\n", (unsigned long long)m.mem.log.state);
    }
    Hash hash = m.mem.log;
    AddState(hash, m.regs);
    return hash.state;
}

// Jumps, repeats and interrupts over many cycles.
u64 OneProgram(Machine& m, Timer& timer, u32 number, u32& finished) {
    Rng rng{0xABCDEF0000000000 | number};
    Reset(m, rng.next());
    auto& code = m.mem.written;
    for (u32 i = 0; i < 0x1000; ++i)
        code[i] = i % 2 ? 0x0100 : 0x4180; // br 0x0100
    for (u32 vector : {6, 14, 22}) {
        code[vector] = 0x77D0;                    // inc a1
        code[vector + 1] = number % 2 ? 0x45C0 : 0x45D0; // reti, retic
    }
    for (u32 at = 0x100; at < 0x140; ++at) {
        u64 kind = rng.below(20);
        u64 v = rng.next();
        u32 op, extra = 0;
        bool two = false;
        switch (kind) {
        case 0: op = 0x0C00 | v % 4; break;            // rep
        case 1: case 2: op = 0x5C00 | v % 4, extra = at + 1 + v / 4 % 6, two = true; break; // bkrep
        case 3: op = 0x57F0 | v % 16; break;           // brr to itself
        case 4: op = 0x5000 | v / 16 % 4 << 4 | v % 16; break; // brr forward
        case 5: op = 0x4380; break;                    // eint
        case 6: op = 0x0080 | v % 32; break;           // modr
        case 7: op = 0xC000 | v % 0x2000; break;       // alu imm8
        case 8: op = 0x41C0, extra = 0x100 + v % 64, two = true; break; // call
        case 9: op = 0x4580 | v % 16; break;           // ret
        case 10: op = v % 2 ? 0xD380 : 0xD390; break;  // cntx
        case 11: op = v % 2 ? 0x9468 : 0x5F48; break;  // bkrepsto, bkreprst
        case 12: op = v % 4 ? 0 : 0xD3C0; break;       // break
        default: op = v % 2 ? 0x67D0 : 0x77D0; break;  // inc
        }
        code[at] = (u16)op;
        if (two && at + 1 < 0x140)
            code[++at] = (u16)extra;
    }
    timer.period = timer.counter = 1 + rng.below(60);
    timer.line = rng.below(5);
    m.regs.pc = 0x100;
    m.regs.sp = 0x8000;
    m.regs.ie = m.regs.im[0] = m.regs.im[1] = m.regs.im[2] = m.regs.imv = 1;
    m.regs.ic[number % 3] = number % 2 == 0;
    m.regs.crep = rng.below(2);
    m.regs.ccnta = rng.below(2);
    Hash hash;
    for (int run = 0; run < 40; ++run) {
        try {
            m.interpreter.Run(rng.below(30));
        } catch (Fault) {
            hash.add(0xFA17);
            break;
        } catch (const UnimplementedException&) {
            hash.add(0xFA17);
            break;
        }
        finished += run == 39;
        hash.add(m.mem.log.state);
        hash.add(timer.counter);
        AddState(hash, m.regs);
    }
    return hash.state;
}

int main(int argc, char** argv) {
    static Machine m;
    if (argc == 3) {
        std::printf("%llx\n", (unsigned long long)OneCase(m, (u16)std::strtoul(argv[1], 0, 16), std::atoi(argv[2]), true));
        return 0;
    }
    auto table = GetDecodeTable<Interpreter>();
    std::vector<std::vector<u16>> opcodes(table.size() + 1);
    for (u32 op = 0; op < 0x10000; ++op) {
        std::size_t i = 0;
        while (i < table.size() && !table[i].Matches((u16)op))
            ++i;
        opcodes[i].push_back((u16)op);
    }
    for (std::size_t i = 0; i < opcodes.size(); ++i) {
        Hash hash;
        u32 cases = 1 + 512 / (u32)opcodes[i].size();
        u32 faults = 0;
        for (u16 op : opcodes[i]) {
            for (u32 n = 0; n < cases; ++n) {
                u64 result = OneCase(m, op, n, false);
                faults += result == 0xFA17;
                hash.add(result);
            }
        }
        std::printf("%016llx %zu %u %s\n", (unsigned long long)hash.state, opcodes[i].size(), faults,
                    i < table.size() ? table[i].GetName() : "undefined");
    }
    u32 finished = 0;
    Timer timer;
    timer.interpreter = &m.interpreter;
    m.timing.RegisterCallbacks(&timer);
    Hash hash;
    for (u32 n = 0; n < 3000; ++n)
        hash.add(OneProgram(m, timer, n, finished));
    std::printf("%016llx 3000 %u programs\n", (unsigned long long)hash.state, 3000 - finished);
}
