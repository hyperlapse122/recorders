using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using Antmicro.Renode.Core;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.CPU;
using Antmicro.Renode.Peripherals.Memory;
using Antmicro.Renode.Peripherals.Timers;
using Antmicro.Renode.Time;
using Antmicro.Renode.Utilities;
using Endianess = ELFSharp.ELF.Endianess;

namespace Antmicro.Renode.Peripherals.CPU
{
    public struct Insn
    {
        public short Form;
        public byte Len;
        public byte Flags;
        public int a,
            b,
            c,
            d,
            e,
            f,
            g,
            h;
    }

    public unsafe class Pi32v2 : BaseCPU
    {
        public Pi32v2(
            IMachine machine,
            MappedMemory rom,
            MappedMemory ram,
            MappedMemory flash,
            MappedMemory psram,
            MappedMemory tags,
            MappedMemory p11ram,
            uint cpuId = 0,
            Pi32v2 bootCore = null
        )
            : base(cpuId, "pi32v2-q32s", machine, Endianess.LittleEndian, CpuBitness.Bits32)
        {
            Map(rom, 0, false);
            Map(ram, RamBase, true);
            Map(flash, FlashBase, false);
            Map(psram, PsBase, true);
            Map(tags, 0x300000, true);
            foreach (var q in p11ram.MappedSegments)
            {
                q.Touch();
                if (q.StartingOffset == 0)
                {
                    p11 = (byte*)q.Pointer;
                    nP11 = (uint)Math.Min(q.Size, (ulong)p11ram.Size);
                }
            }
            nRom = (uint)rom.Size;
            ramStart = RamBase;
            nRam = (uint)ram.Size;
            nFlash = (uint)flash.Size;
            nPs = (uint)psram.Size;
            cRom = new Insn[nRom / 2];
            cFlash = new Insn[nFlash / 2];
            cRam = new Insn[nRam / 2];
            wRam = new uint[nRam / 2];
            CoreNumber = cpuId;
            sharedLock = bootCore == null ? new CoreLock() : bootCore.sharedLock;
            held = bootCore != null;
            this.bootCore = bootCore;
            if (bootCore != null)
                bootCore.partner = this;
            LoadTable();
        }

        private void Map(MappedMemory m, uint at, bool write)
        {
            foreach (var s in m.MappedSegments)
            {
                s.Touch();
                var p = (byte*)s.Pointer;
                for (ulong o = 0; o < s.Size; o += Page)
                {
                    var k = (at + (uint)s.StartingOffset + (uint)o) / Page;
                    readPages[k] = p + o;
                    if (write)
                        writePages[k] = p + o;
                }
            }
        }

        public override string Architecture => "pi32v2";
        public override ulong ExecutedInstructions => total;
        public override RegisterValue PC
        {
            get { return RegisterValue.Create(pc, 32); }
            set { pc = (uint)value.RawValue; }
        }

        // The key of the flash scrambler is a fuse of the chip, so the caller supplies it.
        public void LoadImages(string image, string rom, uint key)
        {
            var img = File.ReadAllBytes(image);
            var d = Br28Image.Descramble(img, (ushort)key);
            machine.SystemBus.WriteBytes(d, FlashBase);
            var cells = NorFlash.Blank((int)FlashSize);
            Array.Copy(img, 0x14, cells, (int)FlashAppOffset, img.Length - 0x14);
            // One internal chip reachable through either pin group, and the external data flash.
            Sfr.Flashes = new[]
            {
                new NorFlash("flash(D3)", 0xfd5300, 3, 0x856015, cells),
                new NorFlash("flash(F4)", 0xfd5500, 4, 0x856015, cells),
                new NorFlash("flash2(C3)", 0xfd5200, 3, 0x856018, NorFlash.Blank(0x1000000)),
            };
            // The same cells are readable through the execute-in-place window. Outside the scrambled image the window shows them as they are.
            var end = (int)FlashAppOffset + img.Length - 0x14;
            Action<int, int> mirror = (a, n) =>
            {
                var k = Math.Max(a, end);
                if (k < a + n)
                    machine.SystemBus.WriteBytes(
                        cells.AsSpan(k, a + n - k).ToArray(),
                        FlashBase + (ulong)k - FlashAppOffset
                    );
            };
            mirror(end, cells.Length - end);
            foreach (var f in Sfr.Flashes.Take(2))
                f.Changed = mirror;
            machine.SystemBus.WriteBytes(File.ReadAllBytes(rom), 0);
            // Hand-off that the bootloader (not part of an update image) performs: r0 -> BOOT_DEVICE_INFO, followed by the flash header.
            var h = new uint[]
            {
                BootInfo + 24,
                FlashAppOffset,
                FlashBase,
                key,
                0,
                0,
                0,
                0,
                FlashSize,
                0x100,
                0,
                0,
                0,
                0,
            };
            for (uint k = 0; k < h.Length; k++)
                machine.SystemBus.WriteDoubleWord(BootInfo + 4 * k, h[k]);
            R[0] = BootInfo;
            SR[14] = SR[13] = 0x19fb00;
        }

        public Br28Sfr Sfr { get; set; }

        public byte LoadByte(uint a) => (byte)Rd8(a);

        public void StoreByte(uint a, byte v)
        {
            Wr8(a, v);
        }

        public string Fault => fault ?? partner?.fault ?? "none";

        // Gives a scripted session an exit status other than 0 when either core stopped.
        public void ExitIfStopped()
        {
            if ((fault ?? partner?.fault) != null)
                Environment.Exit(3);
        }

        // A secondary core sits in reset until its PMU control register releases it, then runs the mask ROM from address 0.
        public void Release()
        {
            if (!held)
                return;
            held = false;
            pc = 0;
            SR[14] = SR[13] = 0x19fb00;
        }

        public int WakeLine { get; set; } // IWKUP_NUM: this request ends idle even when it is not enabled as an interrupt

        public void Wake()
        {
            idle = false;
        }

        public bool Held => held;
        private bool held;
        private readonly CoreLock sharedLock;

        private class CoreLock
        {
            private int owner = -1;

            public bool Take(uint n)
            {
                if (owner >= 0 && owner != n)
                    return false;
                owner = (int)n;
                return true;
            }

            public void Drop(uint n)
            {
                if (owner == n)
                    owner = -1;
            }
        }

        public string Regs()
        {
            return string.Format(
                    "pc={0:x8} rets={1:x8} sp={2:x8} psr={3:x} icfg={4:x} n={5}\n",
                    pc,
                    SR[3],
                    SR[14],
                    SR[5],
                    SR[11],
                    total
                ) + string.Join(" ", R.Select((x, k) => "r" + k + "=" + x.ToString("x")));
        }

        public string Recent()
        {
            var l = new List<string>();
            for (var k = 0; k < Ring; k++)
            {
                var a = ring[(ringAt + k) % Ring];
                if (a != 0)
                    l.Add(a.ToString("x"));
            }
            return string.Join(" ", l);
        }

        // interrupt controller state, driven by the SFR block
        public void SetLine(int n, bool v)
        {
            lock (irqLock)
            {
                line[n] = v;
                Scan();
            }
        }

        public void SetEnable(int n, bool en, int prio)
        {
            lock (irqLock)
            {
                enable[n] = en;
                prios[n] = prio;
                Scan();
            }
        }

        public void SetMask(int m)
        {
            lock (irqLock)
            {
                ipmask = m;
                Scan();
            }
        }

        public bool Line(int n) => line[n];

        private void Scan()
        {
            best = -1;
            var bp = -1;
            for (var n = 0; n < 128; n++)
                if (line[n] && enable[n] && prios[n] >= ipmask && prios[n] > bp)
                {
                    bp = prios[n];
                    best = n;
                }
            bestPrio = bp;
            if (best >= 0)
                wake = true;
        }

        private readonly object irqLock = new object();
        private readonly bool[] line = new bool[128],
            enable = new bool[128];
        private readonly int[] prios = new int[128];
        private int ipmask;
        private volatile int best = -1;
        private int bestPrio;
        private volatile bool wake;

        public override void Reset()
        {
            base.Reset();
            Array.Clear(R, 0, 16);
            Array.Clear(SR, 0, 16);
            fault = null;
            pc = 0;
        }

        // Both application cores advance inside the boot core's turn, a few instructions at a time, so that their hand-offs interleave finely without a tiny Renode quantum.
        public override ExecutionResult ExecuteInstructions(ulong count, out ulong executed)
        {
            executed = 0;
            if (partner == null && bootCore != null)
            {
                executed = count;
                return ExecutionResult.WaitingForInterrupt;
            }
            while (executed < count)
            {
                var n = Math.Min(Slice, count - executed);
                var busy = RunSlice(n);
                if (partner != null)
                    busy |= partner.RunSlice(n);
                if (!busy)
                {
                    executed = count;
                    return ExecutionResult.WaitingForInterrupt;
                }
                executed += n;
            }
            return ExecutionResult.Ok;
        }

        private const ulong Slice = 40;
        private Pi32v2 partner;
        public Pi32v2 Partner => partner;
        private readonly Pi32v2 bootCore;

        private bool RunSlice(ulong count)
        {
            if (fault != null || held || (bootCore ?? partner)?.fault != null)
                return false;
            try
            {
                for (var n = 0ul; n < count; n++)
                {
                    if (best >= 0 && ifThen == 0 && ifElse == 0 && !repOn && TryIrq())
                        idle = false;
                    if (idle)
                    {
                        if (best < 0 && !(WakeLine > 0 && line[WakeLine]))
                            return false;
                        idle = false;
                        continue;
                    }
                    Step();
                    total++;
                }
            }
            catch (Exception ex)
            {
                Fail(ex);
                return false;
            }
            return true;
        }

        private void Fail(Exception ex)
        {
            fault = ex.Message + " at pc=" + cur.ToString("x");
            this.Log(
                LogLevel.Error,
                "CPU stopped: {0}\n{1}\nrecent: {2}",
                fault,
                Regs(),
                Recent()
            );
            if (!(ex is CpuFault))
                this.Log(LogLevel.Error, ex.ToString());
        }

        // A device that reaches into memory on its own timer stops the core like an instruction would. Uncaught, it ends Renode.
        public Action Guarded(Action act) =>
            () =>
            {
                if (fault != null)
                    return;
                try
                {
                    act();
                }
                catch (Exception ex)
                {
                    Fail(ex);
                }
            };

        // A register that answers the same value this many times in a row is one the model lacks: stop and say so.
        public int PollLimit { get; set; } = 3000000;
        private uint pollAt,
            pollValue;
        private int polls;

        public void Polled(uint a, uint v)
        {
            if ((bootCore ?? this).Sfr.Sleeping)
                polls = 0;
            if (a != pollAt || v != pollValue)
            {
                pollAt = a;
                pollValue = v;
                polls = 0;
            }
            else if (PollLimit != 0 && ++polls >= PollLimit)
                throw new CpuFault("endless poll of " + a.ToString("x") + " = " + v.ToString("x"));
        }

        private bool shadow;

        private bool TryIrq()
        {
            // sti takes effect after the next instruction, so the usual "sti; rti" ending is safe.
            if (shadow)
            {
                shadow = false;
                return false;
            }
            int n,
                p;
            lock (irqLock)
            {
                n = best;
                p = bestPrio;
            }
            if (n < 0 || (SR[11] & 0x300) != 0x300 || (SR[11] & 0xff) >> p != 0)
                return false;
            SR[0] = pc;
            if ((SR[11] & 0xff) == 0)
            {
                SR[12] = SR[14];
                SR[14] = SR[13];
            }
            SR[11] = (SR[11] | 1u << p) & ~0x200u; // the handler's own sti lets a higher priority in
            pc = Rd32(VectorBase + 4 * (uint)n);
            return true;
        }

        public uint VectorBase { get; set; } = 0x19fe00;

        private void Rti()
        {
            Jump(SR[0]);
            var l = SR[11] & 0xff;
            if (l != 0)
            {
                var top = 31 - System.Numerics.BitOperations.LeadingZeroCount(l);
                SR[11] &= ~(1u << top);
                if ((SR[11] & 0xff) == 0)
                {
                    SR[13] = SR[14];
                    SR[14] = SR[12];
                }
            }
            SR[11] |= 0x300;
        }

        private void Step()
        {
            cur = pc;
            var i = Fetch(pc);
            next = pc + i.Len;
            pc = next;
            ring[ringAt] = cur;
            ringAt = (ringAt + 1) % Ring;
            var pair = (i.Flags & 1) != 0;
            if (ifThen + ifElse > 0)
            {
                bool run;
                if (ifThen > 0)
                {
                    ifThen--;
                    run = ifCond;
                }
                else
                {
                    ifElse--;
                    run = !ifCond;
                }
                if (!run)
                {
                    if (pair)
                        pc += 2;
                    EndRep();
                    return;
                }
            }
            if (pair)
            {
                Array.Copy(R, save, 16);
                Exec(ref i);
                Array.Copy(R, aout, 16);
                Array.Copy(save, R, 16);
                var j = Fetch(next);
                next += j.Len;
                pc = next;
                Exec(ref j);
                for (var k = 0; k < 16; k++)
                    if (aout[k] != save[k])
                        R[k] = aout[k];
            }
            else
                Exec(ref i);
            EndRep();
        }

        private void EndRep()
        {
            if (!repOn || pc != repEnd)
                return;
            repN--;
            if (repReg >= 0)
                R[repReg] = repN;
            if (repN != 0)
                pc = repStart;
            else
                repOn = false;
        }

        private Insn Fetch(uint a)
        {
            if ((a & 1) != 0)
                throw new CpuFault("odd pc");
            if (a - FlashBase < nFlash)
            {
                ref var x = ref cFlash[(a - FlashBase) >> 1];
                if (x.Len == 0)
                {
                    x = Decode(a);
                }
                return x;
            }
            if (a < nRom)
            {
                ref var x = ref cRom[a >> 1];
                if (x.Len == 0)
                {
                    x = Decode(a);
                }
                return x;
            }
            if (a - ramStart < nRam - 6)
            {
                var o = a - ramStart;
                var w = Rd16(a) | (uint)Rd16(a + 2) << 16;
                ref var x = ref cRam[o >> 1];
                if (x.Len == 0 || wRam[o >> 1] != w || x.Len == 6)
                {
                    x = Decode(a);
                    wRam[o >> 1] = w;
                }
                return x;
            }
            if (a - HeapBase < HeapSize)
                return Decode(a);
            throw new CpuFault("fetch outside memory: " + a.ToString("x"));
        }

        private Insn Decode(uint a)
        {
            uint w0 = Rd16(a),
                w1 = Rd16(a + 2),
                w2 = Rd16(a + 4);
            ulong v1 = w0,
                v2 = w0 << 16 | w1,
                v3 = (ulong)w0 << 32 | (ulong)w1 << 16 | w2;
            foreach (var k in index[w0 >> 8])
            {
                var f = forms[k];
                var v =
                    f.Len == 2 ? v1
                    : f.Len == 4 ? v2
                    : v3;
                if ((v & f.Mask) != f.Match)
                    continue;
                if ((f.Flags & 2) != 0)
                    throw new CpuFault("no semantics for " + f.Id);
                var i = new Insn
                {
                    Form = (short)k,
                    Len = (byte)f.Len,
                    Flags = (byte)f.Flags,
                };
                var n = 0;
                foreach (var x in f.Fields)
                {
                    var r = 0u;
                    foreach (var b in x.Bits)
                        r = r << 1 | (uint)(v >> b & 1);
                    int o;
                    switch (x.Kind)
                    {
                        case 's':
                            o =
                                ((int)(r << (32 - x.Bits.Length)) >> (32 - x.Bits.Length)) * x.Scale
                                + x.Add;
                            break;
                        case 'u':
                            o = r == 0 && x.Zero >= 0 ? x.Zero : (int)r * x.Scale + x.Add;
                            break;
                        case 'b':
                            o = (int)(1u << (int)r);
                            break;
                        case 'B':
                            o = (int)~(1u << (int)r);
                            break;
                        case 'm':
                            o = (int)Mod(r);
                            break;
                        case 'M':
                            o = (int)~Mod(r);
                            break;
                        case 'h':
                            o = (int)r + 8;
                            break;
                        case 'p':
                            o = (int)r * 2;
                            break;
                        default:
                            o = (int)r;
                            break;
                    }
                    switch (n++)
                    {
                        case 0:
                            i.a = o;
                            break;
                        case 1:
                            i.b = o;
                            break;
                        case 2:
                            i.c = o;
                            break;
                        case 3:
                            i.d = o;
                            break;
                        case 4:
                            i.e = o;
                            break;
                        case 5:
                            i.f = o;
                            break;
                        case 6:
                            i.g = o;
                            break;
                        default:
                            i.h = o;
                            break;
                    }
                }
                return i;
            }
            throw new CpuFault(
                "undefined instruction " + w0.ToString("x4") + " " + w1.ToString("x4")
            );
        }

        private static uint Mod(uint r)
        {
            var x = r & 0xff;
            if (r >> 10 == 0)
                switch (r >> 8)
                {
                    case 0:
                        return x;
                    case 1:
                        return x << 16 | x;
                    case 2:
                        return x << 24 | x << 8;
                    default:
                        return x * 0x01010101;
                }
            var y = 0x80 | (r & 0x7f);
            var n = (int)(r >> 7) & 31;
            return y >> n | y << (32 - n);
        }

        // memory
        private byte Rd8(uint a)
        {
            var p = Ptr(a, 1);
            return p != null ? *p : Bus.ReadByte(a, this);
        }

        private ushort Rd16(uint a)
        {
            var p = Ptr(a, 2);
            return p != null ? *(ushort*)p : Bus.ReadWord(a, this);
        }

        private uint Rd32(uint a)
        {
            var p = Ptr(a, 4);
            if (p != null)
                return *(uint*)p;
            var v = Bus.ReadDoubleWord(a, this);
            Polled(a, v);
            return v;
        }

        private ulong Rd64(uint a) => Rd32(a) | (ulong)Rd32(a + 4) << 32;

        private void Wr8(uint a, byte v)
        {
            var p = PtrW(a, 1);
            if (p != null)
                *p = v;
            else
                Bus.WriteByte(a, v, this);
        }

        private void Wr16(uint a, ushort v)
        {
            var p = PtrW(a, 2);
            if (p != null)
                *(ushort*)p = v;
            else
                Bus.WriteWord(a, v, this);
        }

        private void Wr32(uint a, uint v)
        {
            var p = PtrW(a, 4);
            if (p != null)
                *(uint*)p = v;
            else
                Bus.WriteDoubleWord(a, v, this);
        }

        private void Wr64(uint a, ulong v)
        {
            Wr32(a, (uint)v);
            Wr32(a + 4, (uint)(v >> 32));
        }

        private IBusController Bus => machine.SystemBus;

        private byte* Ptr(uint a, uint n)
        {
            if ((a & (n - 1)) != 0)
                throw new CpuFault("unaligned read " + n + " at " + a.ToString("x"));
            if (a - P11Base < nP11)
                return p11 + (a - P11Base);
            if (a < Limit)
            {
                var p = readPages[a / Page];
                if (p != null)
                    return p + a % Page;
            }
            if (a - HeapBase < HeapSize && MmuOn)
                return Translate(a);
            if (a - 0xF00000 >= 0x100000)
                throw new CpuFault("read of unmapped address " + a.ToString("x"));
            return null;
        }

        private byte* PtrW(uint a, uint n)
        {
            if ((a & (n - 1)) != 0)
                throw new CpuFault("unaligned write " + n + " at " + a.ToString("x"));
            if (a - P11Base < nP11)
                return p11 + (a - P11Base);
            if (a < Limit)
            {
                var p = writePages[a / Page];
                if (p != null)
                    return p + a % Page;
            }
            if (a - HeapBase < HeapSize && MmuOn)
                return Translate(a);
            if (a - 0xF00000 >= 0x100000)
                throw new CpuFault("write to unmapped address " + a.ToString("x"));
            return null;
        }

        // MMU: 16-bit entries, bit 15 valid, 128-byte pages numbered from address 0.
        private byte* Translate(uint a)
        {
            var t = TlbBase + 2 * ((a - HeapBase) >> 7);
            var tp = t < Limit ? readPages[t / Page] : null;
            if (tp == null)
                throw new CpuFault("MMU table outside memory: " + t.ToString("x"));
            var e = *(ushort*)(tp + t % Page);
            if ((e & 0x8000) == 0)
                throw new CpuFault("MMU miss at " + a.ToString("x"));
            var q = (uint)(e & 0x7fff) * 128 + (a & 127);
            var qp = q < Limit ? readPages[q / Page] : null;
            if (qp == null)
                throw new CpuFault(
                    "MMU entry "
                        + e.ToString("x")
                        + " for "
                        + a.ToString("x")
                        + " points outside memory"
                );
            return qp + q % Page;
        }

        public bool MmuOn { get; set; }
        public uint TlbBase { get; set; }
        private const uint HeapBase = 0x400000,
            HeapSize = 0xa0000;

        // control flow
        private void Jump(uint t)
        {
            t &= 0x07ffffff;
            pc = t;
            ifThen = ifElse = 0;
            if (repOn && (t < repStart || t > repEnd))
                repOn = false;
        }

        private void Call(uint t)
        {
            // An else part after a call in the then part must not run on return.
            var r = next;
            SR[3] = r & 0x07fffffe;
            Jump(t);
        }

        private void Rep(uint s, uint e, uint n, int reg)
        {
            if (n == 0)
            {
                pc = e;
                return;
            }
            repStart = s;
            repEnd = e;
            repN = n;
            repReg = reg;
            repOn = true;
        }

        private void If(bool c, int t, int e)
        {
            ifCond = c;
            ifThen = t;
            ifElse = e;
        }

        private void Swi(int n)
        {
            SetLine(SwiBase + n, true);
        }

        public int SwiBase { get; set; } = 124;

        private bool Cond(string c)
        {
            bool n = (SR[5] & 8) != 0,
                z = (SR[5] & 4) != 0,
                y = (SR[5] & 2) != 0,
                v = (SR[5] & 1) != 0;
            switch (c)
            {
                case "eq":
                    return z;
                case "ne":
                    return !z;
                case "cs":
                    return y;
                case "cc":
                    return !y;
                case "mi":
                    return n;
                case "pl":
                    return !n;
                case "vs":
                    return v;
                case "vc":
                    return !v;
                case "hi":
                    return y && !z;
                case "ls":
                    return !y || z;
                case "ge":
                    return n == v;
                case "lt":
                    return n != v;
                case "gt":
                    return !z && n == v;
                case "le":
                    return z || n != v;
            }
            throw new CpuFault("condition " + c);
        }

        // registers and stack
        private ulong P(int n) => R[n] | (ulong)R[n + 1] << 32;

        private void WP(int n, ulong v)
        {
            R[n] = (uint)v;
            R[n + 1] = (uint)(v >> 32);
        }

        private uint ReadSr(int n)
        {
            if (n == 15)
                return cur;
            if (n == 6)
                return CoreNumber;
            return SR[n];
        }

        public uint CoreNumber { get; set; }

        private void WriteSr(int n, uint v)
        {
            switch (n)
            {
                case 0:
                case 1:
                case 2:
                case 3:
                    SR[n] = v & 0x07fffffe;
                    break;
                case 4:
                case 6:
                case 15:
                    break;
                case 5:
                    SR[5] = v & 15;
                    break;
                default:
                    SR[n] = v;
                    break;
            }
        }

        private void Push(uint v)
        {
            SR[14] -= 4;
            Wr32(SR[14], v);
        }

        private uint Pop()
        {
            var v = Rd32(SR[14]);
            SR[14] += 4;
            return v;
        }

        private static uint Rl4(int k)
        {
            return k < 4 ? 0xfu & ~((1u << k) - 1) : ((2u << k) - 1) & ~0xfu;
        }

        private void PushMask(uint m)
        {
            for (var k = 15; k >= 0; k--)
                if ((m >> k & 1) != 0)
                    Push(R[k]);
        }

        private void PopMask(uint m)
        {
            for (var k = 0; k < 16; k++)
                if ((m >> k & 1) != 0)
                    R[k] = Pop();
        }

        private void PushSr(uint m)
        {
            var sp = SR[14];
            for (var k = 15; k >= 0; k--)
                if ((m >> k & 1) != 0)
                    Push(k == 14 ? sp : ReadSr(k));
        }

        private void PopSr(uint m)
        {
            var a = SR[14];
            uint? t = null,
                nsp = null;
            for (var k = 0; k < 16; k++)
                if ((m >> k & 1) != 0)
                {
                    var v = Rd32(a);
                    a += 4;
                    if (k == 15)
                        t = v;
                    else if (k == 14)
                        nsp = v;
                    else
                        WriteSr(k, v);
                }
            SR[14] = nsp ?? a;
            if (t.HasValue)
                Jump(t.Value);
        }

        private void Multi(int r, uint m, bool st, bool pre, bool wb)
        {
            var n = (uint)System.Numerics.BitOperations.PopCount(m);
            var b = R[r];
            var a = pre ? b - 4 * n : b;
            if (wb)
                R[r] = pre ? a : b + 4 * n;
            for (var k = 0; k < 16; k++)
                if ((m >> k & 1) != 0)
                {
                    if (st)
                        Wr32(a, k == r ? b : R[k]);
                    else
                        R[k] = Rd32(a);
                    a += 4;
                }
        }

        // arithmetic
        private uint NZ(uint v)
        {
            SR[5] = (SR[5] & ~12u) | (v >> 31) << 3 | (v == 0 ? 4u : 0u);
            return v;
        }

        private uint AddF(uint x, uint y, uint c)
        {
            var s = (ulong)x + y + c;
            var v = (uint)s;
            SR[5] =
                (SR[5] & ~15u)
                | (v >> 31) << 3
                | (v == 0 ? 4u : 0u)
                | (uint)(s >> 32) << 1
                | ((x ^ v) & (y ^ v)) >> 31;
            return v;
        }

        private void C(ulong b, bool f)
        {
            if (f)
                SR[5] = (SR[5] & ~2u) | (uint)(b & 1) << 1;
        }

        private uint Lsl(uint x, uint n, bool f)
        {
            n = Math.Min(n & 255, 32);
            if (n == 0)
                return x;
            C(x >> (int)(32 - n), f);
            return n == 32 ? 0 : x << (int)n;
        }

        private uint Lsr(uint x, uint n, bool f)
        {
            n = Math.Min(n & 255, 32);
            if (n == 0)
                return x;
            C(x >> (int)(n - 1), f);
            return n == 32 ? 0 : x >> (int)n;
        }

        private uint Asr(uint x, uint n, bool f)
        {
            n = Math.Min(n & 255, 32);
            if (n == 0)
                return x;
            C((uint)((int)x >> (int)(n - 1)), f);
            return (uint)((int)x >> (int)Math.Min(n, 31));
        }

        private uint LslSat(uint x, uint n)
        {
            n = Math.Min(n & 255, 32);
            if (n == 0)
                return x;
            C(x >> (int)(32 - n), true);
            var v = (long)(int)x << (int)n;
            return (uint)(int)Math.Clamp(v, int.MinValue, int.MaxValue);
        }

        private static uint Ror(uint x, uint n)
        {
            return System.Numerics.BitOperations.RotateRight(x, (int)n);
        }

        private ulong PShift(ulong x, uint n, int op)
        {
            n = Math.Min(n & 255, 64);
            if (n == 0)
                return x;
            if (op == 0)
            {
                C(x >> (int)(64 - n), true);
                return n == 64 ? 0 : x << (int)n;
            }
            if (op == 1)
            {
                C(x >> (int)(n - 1), true);
                return n == 64 ? 0 : x >> (int)n;
            }
            C((ulong)((long)x >> (int)(n - 1)), true);
            return (ulong)((long)x >> (int)Math.Min(n, 63));
        }

        private uint ShiftR(ulong x, uint n, bool arith, int mode)
        {
            n = Math.Min(n & 255, 64);
            System.Numerics.BigInteger v = arith ? (System.Numerics.BigInteger)(long)x : x;
            C(n == 0 ? 0 : x >> (int)(n - 1), true);
            if (n > 0)
            {
                var one = System.Numerics.BigInteger.One << (int)n;
                var half = one >> 1;
                var q = v >> (int)n;
                var r = v - (q << (int)n);
                if (
                    r > half
                    || r == half
                        && (
                            mode == 0
                            || mode == 1 && !q.IsEven
                            || mode == 2 && v.Sign >= 0
                            || mode == 3 && v.Sign < 0
                        )
                )
                    q += 1;
                v = q;
            }
            if (arith)
                return NZ(
                    (uint)
                        (int)
                            System.Numerics.BigInteger.Min(
                                System.Numerics.BigInteger.Max(v, int.MinValue),
                                int.MaxValue
                            )
                );
            return NZ((uint)System.Numerics.BigInteger.Min(v, uint.MaxValue));
        }

        private uint ShiftSat(ulong x, uint n)
        {
            n = Math.Min(n & 255, 64);
            C(n == 0 ? 0 : x >> (int)(n - 1), true);
            return NZ(
                (uint)(int)Math.Clamp((long)x >> (int)Math.Min(n, 63), int.MinValue, int.MaxValue)
            );
        }

        private uint XchgSat(uint x, uint c)
        {
            var n = (int)(c << 26) >> 26;
            return NZ(n >= 0 ? LslSat(x, (uint)n) : Asr(x, (uint)-n, true));
        }

        private ulong XchgSat64(ulong x, uint c)
        {
            var n = (int)(c << 25) >> 25;
            if (n < 0)
                return PShift(x, (uint)-n, 2);
            if (n == 0)
                return x;
            C(x >> (64 - n), true);
            var v = (System.Numerics.BigInteger)(long)x << n;
            return v > long.MaxValue ? (ulong)long.MaxValue
                : v < long.MinValue ? 1ul << 63
                : (ulong)(long)v;
        }

        private static uint Insert(uint d, uint s, int p, int l)
        {
            var m = l == 0 ? 0u : (uint)((1ul << l) - 1) << p;
            return (d & ~m) | (s << p & m);
        }

        private static uint Extract(uint s, int p, int l, bool sg)
        {
            if (l == 0)
                return 0;
            var v = (s >> p) & (uint)((1ul << l) - 1);
            return sg ? (uint)((int)(v << (32 - l)) >> (32 - l)) : v;
        }

        private static uint Bit(uint n)
        {
            return (n & 255) < 32 ? 1u << (int)(n & 31) : 0;
        }

        private static uint Clz(uint x)
        {
            return (uint)System.Numerics.BitOperations.LeadingZeroCount(x);
        }

        private static uint Rev8(uint x)
        {
            return System.Buffers.Binary.BinaryPrimitives.ReverseEndianness(x);
        }

        private static uint Sgn(uint x)
        {
            return x == 0 ? 0
                : (int)x > 0 ? 1u
                : 0xffffffff;
        }

        private static uint Abs(uint x)
        {
            return x == 0x80000000 ? 0x7fffffff
                : (int)x < 0 ? (uint)-(int)x
                : x;
        }

        private static uint SetHalf(uint d, int hi, uint v)
        {
            return hi != 0 ? (d & 0xffff) | v << 16 : (d & 0xffff0000) | (v & 0xffff);
        }

        private ulong MacC(ulong acc, ulong m, bool neg)
        {
            if (neg)
            {
                C(acc >= m ? 1u : 0u, true);
                return acc - m;
            }
            var s = acc + m;
            C(s < acc ? 1u : 0u, true);
            return s;
        }

        private static uint DivU(uint a, uint b)
        {
            return b == 0 ? 0 : a / b;
        }

        private static uint DivS(uint a, uint b)
        {
            return b == 0 ? 0
                : a == 0x80000000 && b == 0xffffffff ? a
                : (uint)((int)a / (int)b);
        }

        private static ulong Div64U(ulong a, uint b)
        {
            return b == 0 ? 0 : a / b;
        }

        private static ulong Div64S(ulong a, uint b)
        {
            return b == 0 ? 0
                : a == 1ul << 63 && b == 0xffffffff ? a
                : (ulong)((long)a / (int)b);
        }

        private static ulong Mul2(uint ah, uint bh, uint al, uint bl, int mode)
        {
            long h,
                l;
            var x2 = mode >= 2 ? 2 : 1;
            if ((mode & 1) == 0)
            {
                h = Math.Min((long)(ushort)ah * (ushort)bh * x2, uint.MaxValue);
                l = Math.Min((long)(ushort)al * (ushort)bl * x2, uint.MaxValue);
            }
            else
            {
                h = Math.Clamp((long)(short)ah * (short)bh * x2, int.MinValue, int.MaxValue);
                l = Math.Clamp((long)(short)al * (short)bl * x2, int.MinValue, int.MaxValue);
            }
            return (ulong)(uint)h << 32 | (uint)l;
        }

        // float
        // Coprocessor math on a register pair. The table gives no meaning; these come from how the image uses each mode.
        // Fixed point: input Q24, result mantissa in the even word and its Q in the odd one. Bit 4 selects float.
        private static ulong Copex(ulong source, uint mode)
        {
            var even = (uint)source;
            var odd = (uint)(source >> 32);
            const double KH = 0.8281593609602;
            ulong Pair(uint e, uint o) => e | (ulong)o << 32;
            ulong Scaled(double v)
            {
                var q =
                    v == 0
                        ? 29
                        : Math.Clamp(29 - (int)Math.Floor(Math.Log2(Math.Abs(v))), -100, 100);
                return Pair(
                    (uint)(int)Math.Min(Math.Round(Math.ScaleB(v, q)), int.MaxValue),
                    (uint)q
                );
            }
            double fx = (int)even / 16777216.0,
                fl = F(even);
            switch (mode)
            {
                case 0:
                    return Pair(
                        (uint)(int)Math.Round(Math.Cos(fx * Math.PI) * (1 << 29)),
                        (uint)(int)Math.Round(Math.Sin(fx * Math.PI) * (1 << 29))
                    );
                case 6:
                    return Scaled(Math.Exp(fx));
                case 7:
                    if ((int)even <= 0)
                        break;
                    return Pair(
                        (uint)
                            (int)
                                Math.Round(
                                    Math.Log(Math.ScaleB((int)even, -(sbyte)odd)) * 16777216.0
                                ),
                        24
                    );
                case 16:
                    return Pair(
                        U((float)Math.Cos(fl * Math.PI)),
                        fl == 0 ? 0x30800000u : U((float)Math.Sin(fl * Math.PI))
                    );
                case 22:
                    return Pair(U((float)Math.Exp(fl)), 0);
                case 23:
                    if (!(fl > 0))
                        break;
                    return Pair(U((float)Math.Log(fl)), 0);
                case 24:
                    if (!(fl >= 0))
                        break;
                    return Pair(U((float)(Math.Sqrt(fl) * KH)), 0);
            }
            throw new CpuFault("copex mode " + mode + " not modelled for " + source.ToString("x"));
        }

        private static float F(uint x) => BitConverter.UInt32BitsToSingle(x);

        private static uint U(float x) => BitConverter.SingleToUInt32Bits(x);

        private static float Fma(float a, float b, float c, bool neg)
        {
            return neg ? c - a * b : c + a * b;
        }

        private static double Round(float f, string m)
        {
            switch (m)
            {
                case "trunc":
                    return Math.Truncate((double)f);
                case "floor":
                    return Math.Floor((double)f);
                case "ceil":
                    return Math.Ceiling((double)f);
                default:
                    return Math.Round((double)f, MidpointRounding.ToEven);
            }
        }

        private static uint FtoI(uint x, string m)
        {
            var f = F(x);
            if (float.IsNaN(f))
                return x >> 31 != 0 ? 0x80000000 : 0x7fffffff;
            return (uint)(int)Math.Clamp(Round(f, m), int.MinValue, int.MaxValue);
        }

        private static uint FtoU(uint x, string m)
        {
            var f = F(x);
            if (float.IsNaN(f))
                return x >> 31 != 0 ? 0 : 0xffffffff;
            return (uint)Math.Clamp(Round(f, m), 0, uint.MaxValue);
        }

        private uint FMinMax(uint a, uint b, bool max)
        {
            float x = F(a),
                y = F(b);
            SR[5] =
                (SR[5] & ~15u)
                | (
                    float.IsNaN(x) || float.IsNaN(y) ? 3u
                    : x < y ? 8u
                    : x == y ? 6u
                    : 2u
                );
            if (float.IsNaN(x))
                return b;
            if (float.IsNaN(y))
                return a;
            if (x == y)
                return max ? a & b : a | b;
            return max == x > y ? a : b;
        }

        private void Exec(ref Insn i)
        {
            switch (i.Form)
            {
                //EXEC
                default:
                    throw new CpuFault("no semantics for form " + i.Form);
            }
        }

        private class Field
        {
            public char Kind;
            public int[] Bits;
            public int Scale,
                Add,
                Zero;
        }

        private class FormInfo
        {
            public string Id;
            public int Len,
                Flags;
            public ulong Mask,
                Match;
            public Field[] Fields;
        }

        private readonly List<FormInfo> forms = new List<FormInfo>();
        private readonly List<int>[] index = new List<int>[256];

        private void LoadTable()
        {
            for (var k = 0; k < 256; k++)
                index[k] = new List<int>();
            foreach (var l in Table.Split('\n', StringSplitOptions.RemoveEmptyEntries))
            {
                var p = l.TrimEnd('\r').Split(' ');
                var f = new FormInfo
                {
                    Id = p[0],
                    Len = int.Parse(p[1]),
                    Mask = Convert.ToUInt64(p[2], 16),
                    Match = Convert.ToUInt64(p[3], 16),
                    Flags = int.Parse(p[4]),
                };
                f.Fields = p[5]
                    .Split(';', StringSplitOptions.RemoveEmptyEntries)
                    .Select(x =>
                    {
                        var q = x.Split(':');
                        return new Field
                        {
                            Kind = q[0][0],
                            Bits = q[1].Split(',').Select(int.Parse).ToArray(),
                            Scale = int.Parse(q[2]),
                            Add = int.Parse(q[3]),
                            Zero = int.Parse(q[4]),
                        };
                    })
                    .ToArray();
                var s = f.Len * 8 - 8;
                for (var b = 0; b < 256; b++)
                    if ((b & (int)(f.Mask >> s)) == (int)(f.Match >> s))
                        index[b].Add(forms.Count);
                forms.Add(f);
            }
        }

        internal class CpuFault : Exception
        {
            public CpuFault(string m)
                : base(m) { }
        }

        public const int SettingsOffset = 0x1fc000;
        private const uint BootInfo = 0x19fdb0,
            FlashAppOffset = 0x10000,
            FlashSize = 0x200000;
        private readonly byte* p11;
        private readonly uint nP11,
            ramStart;
        private const uint P11Base = 0xF20000;
        private const uint RamBase = 0x100000,
            FlashBase = 0x6000000,
            PsBase = 0x2000000;
        private const int Ring = 64;
        private const uint Page = 0x10000,
            Limit = 0x8000000;
        private readonly byte*[] readPages = new byte*[Limit / Page],
            writePages = new byte*[Limit / Page];
        private readonly uint nRom,
            nRam,
            nFlash,
            nPs;
        private readonly Insn[] cRom,
            cFlash,
            cRam;
        private readonly uint[] wRam;
        private readonly uint[] R = new uint[16],
            SR = new uint[16],
            save = new uint[16],
            aout = new uint[16],
            ring = new uint[Ring];
        private int ringAt,
            ifThen,
            ifElse,
            repReg;
        private bool ifCond,
            repOn,
            idle;
        private uint pc,
            cur,
            next,
            repStart,
            repEnd,
            repN;
        private ulong total;
        private string fault;
        public uint Current => cur;
        private const string Table =
            @"
//TABLE
";
    }
    //SFR
}
