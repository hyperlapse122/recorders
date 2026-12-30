// Register block 0xF00000..0xFFFFFF. Registers without a model read back what was written.
public class Br28Sfr : IDoubleWordPeripheral, IWordPeripheral, IBytePeripheral, IKnownSize
{
    public Br28Sfr(IMachine machine)
    {
        this.machine = machine;
        SetupTimers();
        for (var k = 0; k < Ready.GetLength(0); k++)
            force[Ready[k, 0]] = Ready[k, 1];
    }

    public Pi32v2 Cpu
    {
        get => cpu;
        set
        {
            cpu = value;
            value.Sfr = this;
        }
    }
    private Pi32v2 cpu;
    public Pi32v2 Cpu1 { get; set; }

    private Pi32v2 Core(int n) => n == 0 ? Cpu : Cpu1;

    private void SetLine(int n, bool v)
    {
        Cpu.SetLine(n, v);
        Cpu1.SetLine(n, v);
    }

    public long Size => 0xD8000;

    public void Reset()
    {
        regs.Clear();
    }

    // Register numbers below are absolute addresses; names follow the public BR28 header.
    private const uint Base = 0xF28000,
        Timer0 = 0xfd0400,
        Uart0 = 0xfd2000,
        Spi0 = 0xfd1c00,
        Cpu0 = 0xffe000,
        Bank = 0x800;
    private const uint TimerPending = 1u << 15,
        TimerClear = 1u << 14;
    private static readonly uint[] TimerDividers =
    {
        1,
        4,
        16,
        64,
        2,
        8,
        32,
        128,
        256,
        1024,
        4096,
        16384,
        512,
        2048,
        8192,
        32768,
    };
    private static readonly uint[] TimerSources =
    {
        24000000,
        24000000,
        24000000,
        32768,
        16000000,
        12000000,
        24000000,
        48000000,
        24000000,
        24000000,
        24000000,
        24000000,
        24000000,
        24000000,
        24000000,
        24000000,
    };

    // Status bits that hardware raises on its own: address, bits.
    private static readonly uint[,] Ready =
    {
        { 0xfd3e04, 1 },
        { 0xff0500, 1u << 31 },
        { 0xff0600, 1u << 31 },
        { 0xff0700, 1u << 31 },
        { 0xffe400, 1u << 31 },
        { 0xffe500, 1u << 31 },
        { 0xffec00, 1u << 31 },
        { 0xffed00, 1u << 31 },
    };

    private void SetupTimers()
    {
        for (var k = 0; k < timers.Length; k++)
        {
            var n = k;
            timers[k] = new LimitTimer(
                machine.ClockSource,
                24000000,
                this,
                "timer" + k,
                limit: uint.MaxValue,
                direction: Direction.Ascending,
                enabled: false,
                eventEnabled: true,
                autoUpdate: true
            );
            timers[k].LimitReached += () =>
            {
                if (n < 6)
                    Set(Timer0 + 0x100 * (uint)n, Get(Timer0 + 0x100 * (uint)n) | TimerPending);
                else
                {
                    var c = Cpu0 + Bank * (uint)(n - 6) + 0xec;
                    Set(c, Get(c) | 0x80);
                    Core(n - 6).SetLine(3, true);
                    return;
                }
                SetLine(4 + n, true);
            };
        }
    }

    private void ProgramTimer(int n, bool on, long hz, uint prd, bool restart)
    {
        var t = timers[n];
        t.Enabled = false;
        if (!on)
            return;
        t.Frequency = (ulong)Math.Max(1, hz);
        t.Limit = Math.Max(1, (ulong)prd);
        if (restart || t.Value >= t.Limit)
            t.Value = 0;
        t.Enabled = true;
    }

    private uint Get(uint a)
    {
        regs.TryGetValue(a, out var v);
        return v;
    }

    private void Set(uint a, uint v)
    {
        regs[a] = v;
    }

    public uint ReadDoubleWord(long o)
    {
        var a = Base + ((uint)o & ~3u);
        var v = Get(a);
        if (a - Timer0 < 0x600 && (a & 0xff) == 4)
            v = (uint)timers[(a - Timer0) >> 8].Value;
        else if (a == Cpu0 + 0xf0 || a == Cpu0 + Bank + 0xf0)
            v = (uint)timers[a == Cpu0 + 0xf0 ? 6 : 7].Value;
        else if (a == 0xfd0ec0 + 0 || a == 0xfd3b00 || a == 0xfd3b04)
            v = (uint)rng.Next();
        else if (a - Uart0 < 0x300 && (a & 0xff) == 0)
            v |= 1u << 15;
        else if (((a - Cpu0) & ~Bank) - 0x180 < 0x20 && a >= Cpu0 && a < Cpu0 + 2 * Bank)
        {
            v = 0;
            var b = (int)(((a - Cpu0) & ~Bank) - 0x180) * 8;
            var Cpu = Core((int)((a - Cpu0) / Bank));
            for (var k = 0; k < 32 && b + k < 128; k++)
                if (Cpu.Line(b + k))
                    v |= 1u << k;
        }
        else if (a - PortA < 0x800 && (a & 0xff) == 4)
            v = PortInput((int)((a - PortA) >> 8));
        else if (a == LpTimer + 0x14)
            v = sleepStart < 0 ? 0 : (uint)((Seconds - sleepStart) * 32768);
        else if (a == LpTimer + 8)
            v = (v & ~0x200u) | (sleepStart < 0 ? 0 : 0x200u); // the count can be read
        else if (a == 0xfd1978)
            v = (v & ~6u) | 2; // radio synthesiser calibration always reports lock: there is no radio model
        if (force.TryGetValue(a, out var f))
            v |= f;
        return v;
    }

    public void WriteDoubleWord(long o, uint v)
    {
        var a = Base + ((uint)o & ~3u);
        if (a - Timer0 < 0x600)
        {
            var n = (int)((a - Timer0) >> 8);
            var b = Timer0 + 0x100 * (uint)n;
            if ((a & 0xff) == 4)
            {
                timers[n].Value = v;
                return;
            }
            if ((a & 0xff) == 0)
            {
                var pend = (v & TimerClear) != 0 ? 0 : Get(a) & TimerPending;
                v = (v & ~(TimerPending | TimerClear)) | pend;
                if (pend == 0)
                    SetLine(4 + n, false);
            }
            Set(a, v);
            var c = Get(b);
            if ((a & 0xff) <= 8)
                ProgramTimer(
                    n,
                    (c & 1) != 0,
                    TimerSources[c >> 10 & 15] / TimerDividers[c >> 4 & 15],
                    Get(b + 8),
                    false
                );
            return;
        }
        if (a - Uart0 < 0x300)
        {
            var b = a & ~0xffu;
            var n = (int)((a - Uart0) >> 8);
            if ((a & 0xff) == 0x0c)
                Put(n, (byte)v);
            else if ((a & 0xff) == 0x18 && v != 0)
            {
                for (uint k = 0; k < v; k++)
                    Put(n, machine.SystemBus.ReadByte(Get(b + 0x14) + k));
            }
            Set(a, v);
            return;
        }
        if (a >= Cpu0 && a < Cpu0 + 2 * Bank && ((a - Cpu0) & (Bank - 1)) < 0x400)
        {
            var n = (int)((a - Cpu0) / Bank);
            var r = (a - Cpu0) & (Bank - 1);
            var b0 = Cpu0 + Bank * (uint)n;
            var cpu = Core(n);
            if (r == 0xc0)
            {
                if ((v & 8) != 0)
                    cpu.Wake();
                Set(a, v & ~8u);
                if (n == 1 && (v & 1) != 0)
                    cpu.Release();
                return;
            } // bit 0 runs the core, bit 3 resumes it from idle
            if (r == 0xec)
            {
                var pend = (v & 0x40) != 0 ? 0 : Get(a) & 0x80;
                if (pend == 0)
                    cpu.SetLine(3, false);
                v = (v & ~0xc0u) | pend;
                Set(a, v);
                ProgramTimer(6 + n, (v & 1) != 0, TickHz, Get(b0 + 0xf4), false);
                return;
            }
            if (r == 0xf0)
            {
                timers[6 + n].Value = v;
                return;
            }
            if (r == 0xf4)
            {
                Set(a, v);
                ProgramTimer(6 + n, (Get(b0 + 0xec) & 1) != 0, TickHz, v, false);
                return;
            }
            if (r - 0x100 < 0x40)
            {
                Set(a, v);
                var b = (int)(r - 0x100) * 2;
                for (var k = 0; k < 8; k++)
                    cpu.SetEnable(b + k, (v >> k * 4 & 1) != 0, (int)(v >> k * 4 + 1 & 7));
                return;
            }
            if (r == 0x1a0)
            {
                for (var k = 0; k < 8; k++)
                    if ((v >> k & 1) != 0)
                        cpu.SetLine(cpu.SwiBase + k, true);
                return;
            }
            if (r == 0x1a4)
            {
                for (var k = 0; k < 8; k++)
                    if ((v >> k & 1) != 0)
                        cpu.SetLine(cpu.SwiBase + k, false);
                return;
            }
            if (r == 0x1b0)
                cpu.WakeLine = (int)(v & 127);
            if (r == 0x1a8)
                cpu.SetMask((int)v);
        }
        if (a == 0xf2a400)
            v &= ~0x20u; // P11 reset request completes at once
        if (a == Lrct)
        {
            v = (v & ~0xc0u) | ((v & 1) != 0 ? 0x80u : 0);
            Set(Lrct + 4, 240000000 / 32768 * 32);
        } // low-speed clock measurement: 32 periods counted at 240 MHz
        if (a == P11Sys + 4)
        {
            P2m(Get(P11Sys + 0xc) | v);
            return;
        }
        if (a == P11Sys + 8)
        {
            var left = Get(P11Sys + 0xc) & ~v;
            if ((v & 1) != 0 && awake)
            {
                awake = false;
                left |= 0x20;
            }
            P2m(left);
            return;
        } // bit 0 acknowledges the end of a sleep; the power core answers with bit 5
        if (a == P11Sys)
        {
            Set(a, v);
            P2m(Get(P11Sys + 0xc));
            return;
        }
        if (a == LpTimer + 0xc || a == LpTimer + 0x10)
        {
            Set(a, v);
            ArmSleepTimer(a == LpTimer + 0x10 ? 0 : 1);
            return;
        }
        if (a == LpTimer || a == LpTimer + 4)
        {
            Set(
                a,
                (v & ~0xf0u)
                    | Get(a) & ((v & 0x10) != 0 ? 0u : 0x20u)
                    | Get(a) & ((v & 0x40) != 0 ? 0u : 0x80u)
            );
            return;
        }
        if (a == P11Sys + 0x18)
        {
            P11Request(v);
            return;
        }
        if (a - Sd0 < 0x1c)
        {
            WriteSd(a - Sd0, v);
            return;
        }
        if (a - Rtc < 0x18)
        {
            Set(a, v); // CON0: bit 4 latches the counters into DAT0..4, bit 5 reports them ready
            if (a == Rtc && (v & 0x10) != 0)
            {
                var t = rtcSeconds + (long)machine.ElapsedVirtualTime.TimeElapsed.TotalSeconds;
                var day = (uint)(t / 86400);
                Set(Rtc + 8, day >> 8);
                Set(Rtc + 0xc, day & 0xff);
                Set(Rtc + 0x10, (uint)(t / 3600 % 24));
                Set(Rtc + 0x14, (uint)(t / 60 % 60));
                Set(Rtc + 0x18, (uint)(t % 60));
                Set(Rtc, (v & ~0x10u) | 0x20);
            }
            return;
        }
        if (a == Rtc + 0x18)
        {
            Set(a, v);
            rtcSeconds =
                (
                    (Get(Rtc + 8) << 8 | Get(Rtc + 0xc)) * 86400L
                    + Get(Rtc + 0x10) * 3600
                    + Get(Rtc + 0x14) * 60
                    + v
                ) - (long)machine.ElapsedVirtualTime.TimeElapsed.TotalSeconds;
            return;
        }
        if (a == Adc)
        {
            var pend = (v & 0x40) != 0 ? 0 : Get(a) & 0x80;
            if ((v & 0x10) != 0)
            {
                pend = 0x80;
                Set(Adc + 4, AdcSample(v));
            }
            v = (v & ~0xc0u) | pend;
            Set(a, v);
            SetLine(39, (v & 0xa0) == 0xa0);
            return;
        }
        if (a - AudioAdc < 0x1c)
        {
            WriteAudioAdc(a - AudioAdc, v);
            return;
        }
        if (a == Gpcnt)
        {
            v = (v & ~0xc0u) | ((v & 1) != 0 ? 0x80u : 0);
            Set(Gpcnt + 4, 30720);
        } // RC oscillator measurement: 16 MHz
        if (a == Crc)
        {
            var c = Get(Crc + 4) ^ (v & 0xff) << 8;
            for (var k = 0; k < 8; k++)
                c = (c << 1 ^ ((c & 0x8000) != 0 ? 0x1021u : 0)) & 0xffff;
            Set(Crc + 4, c);
            return;
        } // CRC-16 engine
        if (a - Spi0 < 0x14)
        {
            WriteSpi(a - Spi0, v);
            return;
        }
        if (a == Fft)
        {
            var done = Get(a) & 0x80;
            if ((v & 0x40) != 0)
                done = 0;
            if ((v & 1) != 0)
            {
                RunFft(Get(Fft + 4));
                done = 0x80;
            }
            Set(a, (v & ~0xc1u) | done);
            return;
        }
        if (a - Spi0 - 0x100 < 0x200 && (a & 0xff) < 0x14)
        {
            WriteSerial((a - Spi0) >> 8, a & 0xff, v);
            return;
        }
        if (a - PortC < 0x600 && (a & 0xff) == 0)
        {
            Set(a, v);
            foreach (var f in Flashes)
                if (f.CsReg == a)
                    f.Select((v >> f.CsBit & 1) == 0);
            return;
        }
        if (a == 0xff03fc || a == 0xff0200 || a == 0xfe0000 || a == 0xfd0300)
            v = v == 0xe7 ? Get(a) ^ 1 : 0; // write-enable latch, toggled by its key
        if (a == 0xff0400)
            Cpu.MmuOn = Cpu1.MmuOn = (v & 1) != 0;
        if (a == 0xff0404)
            Cpu.TlbBase = Cpu1.TlbBase = v;
        Set(a, v);
    }

    // SPI0: CON +0 (bit0 on, bit12 receive, bit14 clear pending, bit15 pending), BUF +8, DMA address +0xc, DMA count +0x10.
    private void WriteSpi(uint r, uint v)
    {
        if (r == 0)
        {
            Set(Spi0, (v & ~0xc000u) | ((v & 0x4000) != 0 ? 0 : Get(Spi0) & 0x8000));
            return;
        }
        Set(Spi0 + r, v);
        var rx = (Get(Spi0) & 0x1000) != 0;
        if (r == 8)
            Set(Spi0 + 8, Exchange((byte)v));
        else if (r == 0x10)
        {
            var p = Get(Spi0 + 0xc);
            for (uint k = 0; k < v; k++)
                if (rx)
                    Cpu.StoreByte(p + k, Exchange(0xff));
                else
                    Exchange(Cpu.LoadByte(p + k));
        }
        else
            return;
        Set(Spi0, Get(Spi0) | 0x8000);
    }

    // Fourier engine: CADR points to { config, input, output }. The image has four configurations, all for the forward
    // transform of the Opus MDCT: [31:16] points, [15:12] output gain in bits, [11:8] powers of two in the size.
    // The gain is inferred: the code scales its input down by three bits more than the standard Opus does.
    private const uint Fft = 0xff0900;
    public long FftRuns { get; private set; }

    private void RunFft(uint context)
    {
        uint W(uint a) =>
            Cpu.LoadByte(a)
            | (uint)Cpu.LoadByte(a + 1) << 8
            | (uint)Cpu.LoadByte(a + 2) << 16
            | (uint)Cpu.LoadByte(a + 3) << 24;
        uint config = W(context),
            input = W(context + 4),
            output = W(context + 8);
        var n = (int)(config >> 16);
        if (config != 0x1e03521 && config != 0xf03411 && config != 0x783301 && config != 0x3c3201)
            throw new Pi32v2.CpuFault(
                "Fourier configuration " + config.ToString("x") + " is not modelled"
            );
        var re = new double[n];
        var im = new double[n];
        var cos = new double[n];
        var sin = new double[n];
        for (var k = 0; k < n; k++)
        {
            re[k] = (int)W(input + 8 * (uint)k);
            im[k] = (int)W(input + 8 * (uint)k + 4);
            cos[k] = Math.Cos(2 * Math.PI * k / n);
            sin[k] = Math.Sin(2 * Math.PI * k / n);
        }
        for (var k = 0; k < n; k++)
        {
            double x = 0,
                y = 0;
            for (int j = 0, t = 0; j < n; j++)
            {
                x += re[j] * cos[t] + im[j] * sin[t];
                y += im[j] * cos[t] - re[j] * sin[t];
                if ((t += k) >= n)
                    t -= n;
            }
            foreach (var (at, value) in new[] { (0u, x), (4u, y) })
            {
                var v = (uint)
                    (int)
                        Math.Clamp(
                            Math.Round(value * (1 << (int)(config >> 12 & 15))),
                            int.MinValue,
                            int.MaxValue
                        );
                for (var b = 0; b < 4; b++)
                    Cpu.StoreByte(output + 8 * (uint)k + at + (uint)b, (byte)(v >> 8 * b));
            }
        }
        FftRuns++;
    }

    // Microphone converter. CON: [3:0] rate code, 4 run, 5 interrupt, 6 clears / 7 shows a filled period, [19:16] channels, 20 wide samples.
    // LEN is the ring size and PNS the period, both per channel. HWP is the write index; writing SRN hands samples back.
    private const uint AudioAdc = 0xfe0538;
    private LimitTimer mic;
    private double micPhase;
    public double MicHz { get; set; } = 1000;
    public double MicLevel { get; set; } = 0;
    public long MicPeriods { get; private set; }
    private static readonly int[] MicRates =
    {
        48000,
        44100,
        32000,
        0,
        24000,
        22050,
        16000,
        0,
        12000,
        11025,
        8000,
    };

    private void WriteAudioAdc(uint r, uint v)
    {
        if (r == 0)
        {
            var old = Get(AudioAdc);
            v = (v & ~0xc0u) | ((v & 0x40) != 0 ? 0 : old & 0x80);
            Set(AudioAdc, v);
            if (((old ^ v) & 0x1f) != 0)
            {
                if (mic == null)
                {
                    mic = new LimitTimer(
                        machine.ClockSource,
                        48000,
                        this,
                        "mic",
                        limit: 128,
                        direction: Direction.Ascending,
                        enabled: false,
                        eventEnabled: true,
                        autoUpdate: true
                    );
                    mic.LimitReached += Cpu.Guarded(MicPeriod);
                }
                var code = (int)(v & 15) - 4;
                var hz = code >= 0 && code < MicRates.Length ? MicRates[code] : 0;
                mic.Enabled = false;
                if ((v & 0x10) != 0 && hz != 0)
                {
                    mic.Frequency = (ulong)hz;
                    mic.Limit = Math.Max(1, Get(AudioAdc + 0xc) & 0xffff);
                    mic.Value = 0;
                    mic.Enabled = true;
                    Set(AudioAdc + 0x10, 0);
                    serialLog.Add(
                        string.Format(
                            "{0:0.000}s microphone on, {1} Hz, con={2:x}",
                            machine.ElapsedVirtualTime.TimeElapsed.TotalSeconds,
                            hz,
                            v
                        )
                    );
                }
                else
                    serialLog.Add(
                        string.Format(
                            "{0:0.000}s microphone off",
                            machine.ElapsedVirtualTime.TimeElapsed.TotalSeconds
                        )
                    );
            }
            SetLine(68, (v & 0xa0) == 0xa0);
            return;
        }
        Set(AudioAdc + r, v);
    }

    private void MicPeriod()
    {
        uint con = Get(AudioAdc),
            at = Get(AudioAdc + 4),
            len = Get(AudioAdc + 8) & 0xffff,
            n = Get(AudioAdc + 0xc) & 0xffff,
            w = Get(AudioAdc + 0x10) & 0xffff,
            ch = (uint)System.Numerics.BitOperations.PopCount(con >> 16 & 15),
            size = (con & 0x100000) != 0 ? 4u : 2u;
        if (len == 0 || ch == 0)
            return;
        for (; n > 0; n--)
        {
            var x = (int)(Math.Sin(micPhase) * MicLevel * (size == 4 ? 0x7fffff : 0x7fff));
            micPhase += 2 * Math.PI * MicHz / mic.Frequency;
            if (micPhase > 2 * Math.PI)
                micPhase -= 2 * Math.PI;
            for (uint c = 0; c < ch; c++)
            for (uint k = 0; k < size; k++)
                Cpu.StoreByte(at + (w * ch + c) * size + k, (byte)(x >> (int)(8 * k)));
            w = (w + 1) % len;
        }
        MicPeriods++;
        Set(AudioAdc + 0x10, w);
        Set(AudioAdc, con | 0x80);
        SetLine(68, (con & 0x20) != 0);
    }

    // SPI1 and SPI2: same registers, bit 13 enables the interrupt. SPI1 drives one RGB LED: each colour bit is one byte, long high for 1.
    private void WriteSerial(uint n, uint r, uint v)
    {
        var b = Spi0 + n * 0x100;
        if (r == 0)
            v = (v & ~0xc000u) | ((v & 0x4000) != 0 ? 0 : Get(b) & 0x8000);
        Set(b + r, v);
        if (r == 8 || r == 0x10)
        {
            var p = Get(b + 0xc);
            var data =
                r == 8
                    ? new[] { (byte)v }
                    : Enumerable
                        .Range(0, (int)v & 0xffff)
                        .Select(k => Cpu.LoadByte(p + (uint)k))
                        .ToArray();
            if (r == 0x10 && (Get(b) & 0x1000) != 0)
                for (uint k = 0; k < (v & 0xffff); k++)
                    Cpu.StoreByte(p + k, 0xff);
            else if (n == 1)
                Led(data);
            else
                serialLog.Add("spi" + n + " " + BitConverter.ToString(data.Take(32).ToArray()));
            if (r == 8)
                Set(b + 8, 0xff);
            Set(b, Get(b) | 0x8000);
        }
        SetLine((int)(16 + n), (Get(b) & 0xa000) == 0xa000);
    }

    private void Led(byte[] d)
    {
        var bits = d.SkipWhile(x => x == 0)
            .TakeWhile(x => x != 0)
            .Select(x => Convert.ToString(x, 2).Count(c => c == '1') > 4 ? 1 : 0)
            .ToArray();
        if (bits.Length == 0 || bits.Length % 24 != 0)
        {
            serialLog.Add("spi1 " + BitConverter.ToString(d.Take(32).ToArray()));
            return;
        }
        var s = "";
        for (var k = 0; k < bits.Length; k += 8)
            s +=
                (k % 24 == 0 ? " #" : "")
                + bits.Skip(k).Take(8).Aggregate(0, (x, y) => x * 2 + y).ToString("x2");
        if (s != led)
        {
            led = s;
            serialLog.Add(
                string.Format(
                    "{0:0.000}s led{1}",
                    machine.ElapsedVirtualTime.TimeElapsed.TotalSeconds,
                    s
                )
            );
        }
    }

    private string led = "";
    private readonly List<string> serialLog = new List<string>();

    public string SerialLog() => string.Join("\n", serialLog.Take(400));

    private byte Exchange(byte b)
    {
        foreach (var f in Flashes)
            if (f.Selected)
                return f.Exchange(b);
        return 0xff;
    }

    public NorFlash[] Flashes { get; set; } = new NorFlash[0];

    // Settings area of the internal flash: a header, then records of { check, id, length } and data.
    public void LoadSettings(string path)
    {
        File.ReadAllBytes(path).CopyTo(Flashes[0].Cells, SettingsAt);
        Flashes[0].Changed(SettingsAt, Flashes[0].Cells.Length - SettingsAt);
    }

    private int SettingsAt => Pi32v2.SettingsOffset;

    private const uint PortC = 0xfd5200,
        Crc = 0xfd3500,
        Adc = 0xfd3100,
        Sd0 = 0xfd1400,
        Gpcnt = 0xfd1100,
        Rtc = 0xf2d210,
        P11Sys = 0xf2a600,
        Lrct = 0xfd3600;

    // GPIO: an output reads back its level, a driven input reads the outside level, otherwise the pull resistor decides.
    private uint PortInput(int n)
    {
        var b = PortA + 0x100 * (uint)n;
        uint o = Get(b),
            dir = Get(b + 8),
            pu = Get(b + 0x10);
        return (o & ~dir | dir & (extMask[n] & extLevel[n] | ~extMask[n] & pu)) & 0xffff;
    }

    public void Pin(string name, int level)
    {
        var n = "ABCDEFGP".IndexOf(name[1]);
        if (name[1] == 'G')
            n = 5;
        if (name[1] == 'P')
            n = 7;
        var bit = 1u << int.Parse(name.Substring(2));
        if (level < 0)
            extMask[n] &= ~bit;
        else
        {
            extMask[n] |= bit;
            extLevel[n] = level != 0 ? extLevel[n] | bit : extLevel[n] & ~bit;
        }
        WakeUp();
    }

    private readonly uint[] extMask = new uint[8],
        extLevel = new uint[8];
    private const uint PortA = 0xfd5000;

    // SD host. CON0: [2:0] response type starts a command, 5 no response, 6 clears / 7 shows command done, [10:8] single-block data (6 read, 5 write), 14 clears / 15 shows data done.
    // CON1: 6 and 7 enable the command and data interrupts, [3:1] write status token. CON2: block size - 1. CTU_CON: like CON0 for CTU_CNT + 1 blocks.
    private void WriteSd(uint r, uint v)
    {
        var old = Get(Sd0 + r);
        if (r == 0)
            v =
                (v & ~0xc0e0u)
                | ((v & 0x40) != 0 ? 0 : old & 0xa0)
                | ((v & 0x4000) != 0 ? 0 : old & 0x8000);
        else if (r == 0x14)
            v = (v & ~0xc0u) | ((v & 0x40) != 0 ? 0 : old & 0x80);
        Set(Sd0 + r, v);
        if (r == 0 && (v & 7) != 0)
        {
            var p = Get(Sd0 + 0xc);
            var q = new byte[5];
            for (uint k = 0; k < 5; k++)
                q[k] = Cpu.LoadByte(p + k);
            var resp = Card.Command(
                q[0] & 0x3f,
                (uint)(q[1] << 24 | q[2] << 16 | q[3] << 8 | q[4])
            );
            for (uint k = 0; resp != null && k < resp.Length; k++)
                Cpu.StoreByte(p + 6 + k, resp[k]);
            Set(Sd0, (Get(Sd0) & ~7u) | 0x80 | (resp == null && (v & 7) != 7 ? 0x20u : 0));
            if (resp != null)
                SdData();
        }
        else if (r == 0 && (v & 0x700) != 0 || r == 0x18 && (Get(Sd0 + 0x14) & 0x700) != 0)
            SdData();
        uint c0 = Get(Sd0),
            c1 = Get(Sd0 + 4),
            ctu = Get(Sd0 + 0x14);
        SetLine(
            20,
            (c0 & 0x80) != 0 && (c1 & 0x40) != 0
                || (c0 & 0x8000) != 0 && (c1 & 0x80) != 0
                || (ctu & 0x80) != 0 && (ctu & 6) != 0
        );
    }

    private void SdData()
    {
        uint one = Get(Sd0) >> 8 & 7,
            many = Get(Sd0 + 0x14) >> 8 & 7,
            dir = many != 0 ? many : one,
            p = Get(Sd0 + 0x10),
            size = Get(Sd0 + 8) + 1;
        if (dir == 0 || !Card.Transferring(dir == 5))
            return;
        for (var n = many != 0 ? Get(Sd0 + 0x18) + 1 : 1; n > 0; n--)
        {
            if (dir == 6)
            {
                var b = Card.Read((int)size);
                for (uint k = 0; k < size; k++)
                    Cpu.StoreByte(p + k, b[k]);
            }
            else
            {
                var b = new byte[size];
                for (uint k = 0; k < size; k++)
                    b[k] = Cpu.LoadByte(p + k);
                Card.Write(b);
            }
            p += size;
        }
        Set(Sd0, (Get(Sd0) & ~0x700u) | 0x8000);
        Set(Sd0 + 4, (Get(Sd0 + 4) & ~0xeu) | 4);
        if (many != 0)
            Set(Sd0 + 0x14, (Get(Sd0 + 0x14) & ~0x700u) | 0x80);
    }

    public void CardFile(string path)
    {
        Card.Attach(path);
    }

    public EmmcCard Card { get; } = new EmmcCard();
    private long rtcSeconds;

    // The P11 power core runs a different instruction set, so its firmware is loaded but not executed. This stands in for its mailbox.
    private void P2m(uint pending)
    {
        Set(P11Sys + 0xc, pending);
        SetLine(32, (pending & Get(P11Sys)) != 0);
    }

    private void P11Request(uint bits)
    {
        if ((bits & 0x400) != 0)
        {
            Cpu.StoreByte(0xf27f43, Cpu.LoadByte(0xf27f87));
            P2m(Get(P11Sys + 0xc) | 0x1000);
            bits &= ~0x400u;
        } // synchronous command: echo it back
        if ((bits & 1) != 0) // sleep: the power core stops the clocks until its 32,768 Hz timer or a key ends the sleep
        {
            sleeping = true;
            Sleeps++;
            sleepStart = Seconds;
            ArmSleepTimer(0);
            ArmSleepTimer(1);
            bits &= ~1u;
        }
        if (bits != 0)
            this.Log(LogLevel.Debug, "Power core request {0:x} has no model", bits);
    }

    // The low-power timer counts from the start of the sleep. RSC (+0x10) is the wake mark and PRD (+0xc) the end; after an
    // early wake the image moves both closer while the count goes on.
    private readonly LimitTimer[] sleepTimers = new LimitTimer[2];
    private double sleepStart = -1;
    private double Seconds => machine.ElapsedVirtualTime.TimeElapsed.TotalSeconds;

    private void ArmSleepTimer(int which)
    {
        if (sleepTimers[which] != null)
            sleepTimers[which].Enabled = false;
        sleepTimers[which] = null;
        if (sleepStart < 0)
            return;
        var mark = which == 0 ? 0x20u : 0x80u;
        var ticks = Get(LpTimer + (which == 0 ? 0x10u : 0xcu)) - (Seconds - sleepStart) * 32768;
        var t = new LimitTimer(
            machine.ClockSource,
            32768,
            this,
            "sleep",
            limit: (ulong)Math.Max(1, ticks),
            direction: Direction.Ascending,
            enabled: true,
            eventEnabled: true,
            workMode: WorkMode.OneShot
        );
        t.LimitReached += () =>
        {
            foreach (var c in new[] { LpTimer, LpTimer + 4 })
                Set(c, Get(c) | mark);
            if (which == 1)
                sleepStart = -1;
            WakeUp();
        };
        sleepTimers[which] = t;
    }

    private void WakeUp()
    {
        if (!sleeping)
            return;
        sleeping = false;
        awake = true;
        P2m(Get(P11Sys + 0xc) | 1);
    }

    private bool sleeping,
        awake;
    public long Sleeps { get; private set; }
    public bool Sleeping => sleeping;
    private const uint LpTimer = 0xf2a900;


    // 10-bit converter, 3.3 V full scale. PMU channel 0 is the bandgap, 4 the die temperature, 6 the battery behind a 1:4 divider.
    private uint AdcSample(uint con)
    {
        var mv = 0;
        if ((con & 0x400000) != 0)
        {
            var ch = (int)(Get(0xf2c250) >> 1) & 15;
            mv =
                ch == 0 ? 800
                : ch == 4 ? 650
                : ch == 6 ? BatteryMillivolts / 4
                : 0;
        }
        else
            mv = 3300;
        return (uint)(mv * 1023 / 3300);
    }

    public int BatteryMillivolts { get; set; } = 4000;
    public long TickHz { get; set; } = 120000000;

    private void Put(int n, byte b)
    {
        if (b != '\n' && line[n].Length < 400)
        {
            if (b != '\r')
                line[n]
                    .Append(
                        b >= 32 && b < 127 ? ((char)b).ToString() : string.Format("<{0:x2}>", b)
                    );
            return;
        }
        console.Add("uart" + n + ": " + line[n]);
        line[n].Clear();
    }

    public string Console() =>
        string.Join("\n", console) + "\n" + string.Join("|", line.Select(x => x.ToString()));

    private readonly LimitTimer[] timers = new LimitTimer[8];
    private readonly System.Text.StringBuilder[] line =
    {
        new System.Text.StringBuilder(),
        new System.Text.StringBuilder(),
        new System.Text.StringBuilder(),
    };
    private readonly List<string> console = new List<string>();
    private readonly Dictionary<uint, uint> force = new Dictionary<uint, uint>();

    public ushort ReadWord(long o) => (ushort)(ReadDoubleWord(o) >> (int)(o & 2) * 8);

    public byte ReadByte(long o) => (byte)(ReadDoubleWord(o) >> (int)(o & 3) * 8);

    public void WriteWord(long o, ushort v)
    {
        WriteLane(o, v, 0xffff);
    }

    public void WriteByte(long o, byte v)
    {
        WriteLane(o, v, 0xff);
    }

    private void WriteLane(long o, uint v, uint m)
    {
        var s = (int)(o & 3) * 8;
        WriteDoubleWord(o & ~3L, s == 0 ? v : (Get(Base + ((uint)o & ~3u)) & ~(m << s)) | v << s);
    }

    private readonly Dictionary<uint, uint> regs = new Dictionary<uint, uint>();
    private readonly Random rng = new Random(1);
    private readonly IMachine machine;
}

//RADIO

// eMMC in sector mode with sparse contents, optionally kept in a host file.
public class EmmcCard
{
    public uint Sectors { get; set; } = 0x7400000; // 58 GiB, the usual user area of a 64 GB part

    public byte[] Command(int c, uint arg)
    {
        switch (c)
        {
            case 0:
                state = 0;
                mode = 0;
                return null;
            case 1:
                state = 1;
                return new byte[] { 0x3f, 0xc0, 0xff, 0x80, 0x80, 0xff };
            case 2:
                state = 2;
                return Long(
                    new byte[]
                    {
                        0x15,
                        0x01,
                        0,
                        (byte)'R',
                        (byte)'E',
                        (byte)'N',
                        (byte)'O',
                        (byte)'D',
                        (byte)'E',
                        1,
                        0,
                        0,
                        0,
                        1,
                        0x11,
                    }
                );
            case 3:
                state = 3;
                return Status(c);
            case 7:
                state = arg >> 16 == 0 ? 3 : 4;
                return Status(c);
            case 8:
                if (state != 4)
                    return null;
                ext = true;
                mode = 1;
                return Status(c);
            case 9:
                return Long(
                    new byte[]
                    {
                        0xd0,
                        0x4f,
                        1,
                        0x32,
                        0x0f,
                        0x59,
                        0x83,
                        0xff,
                        0xff,
                        0xff,
                        0xff,
                        0xef,
                        0x8a,
                        0x40,
                        0x40,
                    }
                );
            case 12:
                mode = 0;
                state = 4;
                return Status(c);
            case 17:
            case 18:
                ext = false;
                at = arg;
                mode = 1;
                state = 5;
                return Status(c);
            case 24:
            case 25:
                at = arg;
                mode = 2;
                state = 6;
                return Status(c);
            case 6:
            case 13:
            case 16:
            case 23:
            case 35:
            case 36:
            case 38:
                return Status(c);
            default:
                return null;
        }
    }

    public bool Transferring(bool write) => mode == (write ? 2 : 1);

    public byte[] Read(int n)
    {
        var b = new byte[Math.Max(n, 512)];
        if (ext)
        {
            ext = false;
            mode = 0;
            b[192] = 8;
            b[196] = 0x57;
            b[215] = (byte)(Sectors >> 24);
            b[214] = (byte)(Sectors >> 16);
            b[213] = (byte)(Sectors >> 8);
            b[212] = (byte)Sectors;
            return b;
        }
        reads++;
        if (file != null)
        {
            file.Seek(at * 512L, SeekOrigin.Begin);
            file.ReadExactly(b, 0, (int)Math.Min(512, Math.Max(0, file.Length - at * 512L)));
        }
        else if (cells.TryGetValue(at, out var s))
            Array.Copy(s, b, 512);
        at++;
        return b;
    }

    public void Write(byte[] b)
    {
        writes++;
        if (file != null)
        {
            file.Seek(at * 512L, SeekOrigin.Begin);
            file.Write(b, 0, b.Length);
            file.Flush();
        }
        else
            cells[at] = b;
        at++;
    }

    public void Attach(string path)
    {
        file = new FileStream(path, FileMode.Open, FileAccess.ReadWrite);
        Sectors = (uint)(file.Length / 512);
    }

    private byte[] Status(int c)
    {
        var s = (uint)state << 9 | 0x100;
        return new byte[]
        {
            (byte)c,
            (byte)(s >> 24),
            (byte)(s >> 16),
            (byte)(s >> 8),
            (byte)s,
            0xff,
        };
    }

    private static byte[] Long(byte[] b) =>
        new byte[] { 0x3f }
            .Concat(b)
            .Concat(new byte[] { 0xff })
            .ToArray();

    private int state,
        mode;
    private bool ext;
    private uint at;
    private long reads,
        writes;
    private FileStream file;
    private readonly Dictionary<uint, byte[]> cells = new Dictionary<uint, byte[]>();
}

// SPI NOR flash as the driver sees it: raw cells, program only clears bits, erase sets them.
public class NorFlash
{
    public NorFlash(string name, uint csReg, int csBit, uint id, byte[] cells)
    {
        Name = name;
        CsReg = csReg;
        CsBit = csBit;
        this.id = id;
        Cells = cells;
    }

    public static byte[] Blank(int size) => Enumerable.Repeat((byte)0xff, size).ToArray();

    public string Name { get; }
    public uint CsReg { get; }
    public int CsBit { get; }
    public bool Selected { get; private set; }
    public byte[] Cells { get; }
    public Action<int, int> Changed = (a, n) => { };

    public void Select(bool on)
    {
        if (on == Selected)
            return;
        Selected = on;
        if (on)
        {
            count = 0;
            cmd = 0;
            return;
        }
        if (cmd == 0x02 && count > 4)
        {
            writeEnabled = false;
            Changed(start & ~0xff, 256);
        }
        if (count == 4 && writeEnabled)
        {
            if (cmd == 0x81)
                Erase(256);
            else if (cmd == 0x20)
                Erase(0x1000);
            else if (cmd == 0x52)
                Erase(0x8000);
            else if (cmd == 0xd8)
                Erase(0x10000);
        }
    }

    public byte Exchange(byte b)
    {
        var n = count++;
        if (n == 0)
        {
            cmd = b;
            at = start = 0;
            if (b == 6)
                writeEnabled = true;
            if (b == 4)
                writeEnabled = false;
            return 0xff;
        }
        if (cmd == 0x9f)
            return (byte)(n < 4 ? id >> 8 * (3 - n) : 0);
        if (cmd == 0x05)
            return (byte)(writeEnabled ? 2 : 0);
        if (cmd == 0x4b)
            return n < 5 ? (byte)0xff : (byte)(n - 5);
        if (n <= 3)
        {
            at = start = (start << 8 | b) & 0xffffff;
            return 0xff;
        }
        if (cmd == 0x02)
        {
            if (writeEnabled)
            {
                var p = (start & ~0xff) | ((start + n - 4) & 0xff);
                Cells[p % Cells.Length] &= b;
            }
            return 0xff;
        }
        var skip =
            cmd == 0x03 ? 0
            : cmd == 0xeb ? 3
            : cmd == 0x0b || cmd == 0x3b || cmd == 0x6b || cmd == 0xbb ? 1
            : -1;
        if (skip < 0)
            return 0xff;
        if (n - 4 < skip)
            return 0xff;
        return Cells[at++ % Cells.Length];
    }

    private void Erase(int n)
    {
        var a = start & ~(n - 1) & (Cells.Length - 1);
        for (var k = 0; k < n; k++)
            Cells[a + k] = 0xff;
        writeEnabled = false;
        Changed(a, n);
    }

    private readonly uint id;
    private byte cmd;
    private int count,
        start,
        at;
    private bool writeEnabled;
}

public static class Br28Image
{
    // The flash controller descrambles 32-byte blocks with a CRC16-polynomial keystream; the image file itself is never changed.
    public static byte[] Descramble(byte[] img, ushort key)
    {
        var o = new byte[img.Length - 0x14];
        for (var i = 0; i < o.Length; i += 32)
        {
            var k = (uint)(key ^ (i >> 2)) & 0xffff;
            for (var j = i; j < i + 32 && j < o.Length; j++)
            {
                o[j] = (byte)(img[j + 0x14] ^ k);
                k = (k << 1 ^ ((k & 0x8000) != 0 ? 0x1021u : 0)) & 0xffff;
            }
        }
        return o;
    }
}
