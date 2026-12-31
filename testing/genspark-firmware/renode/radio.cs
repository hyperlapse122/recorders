// Bluetooth baseband. The firmware's own link layer programs it through registers and a parameter block in RAM; the model
// moves link-layer packets between that block and one peer on a local socket. Radio frequency, channel choice, whitening,
// access codes and CRC are not modelled: every packet arrives.
[AllowedTranslations(AllowedTranslation.ByteToDoubleWord | AllowedTranslation.WordToDoubleWord)]
public class Br28Radio : IDoubleWordPeripheral, IKnownSize
{
    public Br28Radio(IMachine machine)
    {
        this.machine = machine;
        clock = Timer("clock", ulong.MaxValue, () => { });
        clock.Enabled = true;
        for (var k = 0; k < Links; k++)
        {
            var n = k;
            links[n] = new Link { Timer = Timer("link" + n, 1, () => Cpu.Guarded(() => Event(n))(), WorkMode.OneShot) };
        }
        for (var k = 0; k < alarms.Length; k++)
        {
            var n = k;
            alarms[n] = Timer(
                "alarm" + n,
                1,
                () =>
                {
                    alarmPending |= 1u << n;
                    Lines();
                },
                WorkMode.OneShot
            );
        }
    }

    public long Size => 0x20000;

    public Pi32v2 Cpu { get; set; }

    // The peer connects to this port on the loopback interface.
    public int Port
    {
        get => port;
        set
        {
            port = value;
            peer = new Peer(value);
            var tick = Timer("tick", Tick, () => peer.Wait(Now));
            tick.Enabled = true;
        }
    }

    // Link-layer packets in both directions, without their contents.
    public string Packets() => string.Join("\n", packets);

    public void Reset()
    {
        Array.Clear(regs, 0, regs.Length);
    }

    public uint ReadDoubleWord(long o)
    {
        switch (o)
        {
            case 0xb4:
                return (uint)(Now / 156.25) & 0xffff;
            case 0xb8:
                return (uint)((ulong)(Now / 156.25) >> 16) & 0xfff;
            case 0xa8:
                return alarmPending;
            case 0xb0:
                return 0;
            case 0xfc70:
                return regs[o / 4] | 4; // the link clock is running again after a sleep
            case Port0:
                return regs[o / 4];
            case Port0 + 8:
                return portData;
            case LinkPending:
                return linkPending;
            case Clock:
            case Clock2:
                return (uint)Now & 0xffff;
            case Clock + 4:
            case Clock2 + 4:
                return (uint)(Now >> 16) & 0xfff;
        }
        return regs[o / 4];
    }

    public void WriteDoubleWord(long o, uint v)
    {
        var old = regs[o / 4];
        regs[o / 4] =
            o == 0xfc00 ? v & 0xffff
            : o == 0x12c ? (v & ~6u) | ((v & 1) != 0 ? 4u : 0) // bit 0 asks the link clock to sleep, [2:1] = 2 says it does
            : v;
        switch (o)
        {
            case 0xac:
                for (var n = 0; n < alarms.Length; n++)
                    if (((v ^ old) >> n & 1) != 0)
                        ArmAlarm(n);
                break;
            case 0xb0:
                alarmPending &= ~v;
                Lines();
                break;
            case Port0:
                Command(v);
                break;
            case LinkEnable:
                for (var n = 0; n < Links; n++)
                    if (((old & ~v) >> n & 1) != 0)
                        links[n].Timer.Enabled = false;
                Lines();
                break;
            case LinkAck:
                linkPending &= ~v;
                regs[o / 4] = 0;
                Lines();
                break;
            default:
                if (o >= AlarmAt && o < AlarmAt + 0x40 && (regs[0xac / 4] >> (int)((o - AlarmAt) / 4) & 1) != 0)
                    ArmAlarm((int)((o - AlarmAt) / 4));
                break;
        }
    }

    private const long AlarmAt = 0x68,
        Select = 0x8004,
        Port0 = 0x801c,
        LinkEnable = 0x8028,
        LinkAck = 0x802c,
        LinkPending = 0x8030,
        Clock = 0x80e4,
        Clock2 = 0x80ec,
        BlockTable = 0xfc84;
    private const int Links = 8,
        Slot = 625,
        Tick = 10000;

    // Microseconds since the start, including the instructions of the current turn.
    private ulong Now
    {
        get
        {
            var at = clock.Value;
            var done = Cpu?.ExecutedInstructions ?? 0;
            if (at != turnAt)
            {
                turnAt = at;
                turnStart = done;
            }
            return Math.Max(last, last = Math.Max(last, at + (done - turnStart) / Cpu.PerformanceInMips));
        }
    }
    private ulong turnAt,
        turnStart,
        last;

    private LimitTimer Timer(string name, ulong limit, Action due, WorkMode mode = WorkMode.Periodic)
    {
        var t = new LimitTimer(
            machine.ClockSource,
            1000000,
            this,
            name,
            limit: limit,
            direction: Direction.Ascending,
            enabled: false,
            eventEnabled: true,
            workMode: mode
        );
        t.LimitReached += due;
        return t;
    }

    private static void Start(LimitTimer t, ulong after)
    {
        t.Enabled = false;
        t.Limit = Math.Max(1, after);
        t.Value = 0;
        t.Enabled = true;
    }

    // One-shot alarms of the link clock, which counts quarter slots. The compare value is in slots.
    private void ArmAlarm(int n)
    {
        alarms[n].Enabled = false;
        if ((regs[0xac / 4] >> n & 1) == 0)
            return;
        var now = Now;
        var wait = (regs[AlarmAt / 4 + n] - (uint)(now / Slot)) & 0x3ffffff;
        Start(alarms[n], wait == 0 || wait >= 0x2000000 ? 1 : wait * Slot - now % Slot);
    }

    private void Lines()
    {
        var link = linkPending & regs[LinkEnable / 4];
        Line(76, alarmPending != 0);
        Line(78, (link & 0xff00) != 0);
        Line(79, (link & 0xff) != 0);
    }

    private void Line(int n, bool v)
    {
        Cpu.SetLine(n, v);
        Cpu.Partner.SetLine(n, v);
    }

    // Per-link registers sit behind a command port: [3:0] = 5 writes, 2 reads, [7:4] is the link and [14:10] the register.
    private void Command(uint v)
    {
        var n = (int)(v >> 4) & 7;
        var r = (int)(v >> 10) & 31;
        var l = links[n];
        if ((v & 15) == 5)
        {
            l.Reg[r] = regs[(Port0 + 4) / 4] & 0xffff;
            if (l.Open && l.State != Peripheral)
            {
                l.Open = false;
                peer?.End(); // the firmware gave the connection up
            }
            if (r == 14 && (l.Reg[14] & 0x8000) != 0)
                Schedule(l, Now + (Wide(l, 0) + 1) * Slot);
            else if (r == 15 && l.State == Peripheral && !l.Timer.Enabled)
                Schedule(l, connectedAt + 1250 + (l.Reg[4] & 0x7fff) * Slot);
        }
        else
        {
            var left = l.Timer.Enabled && l.Next > Now ? (l.Next - Now) / Slot : 0;
            portData =
                r == 0 ? (uint)left & 0xffff
                : r == 14 ? (l.Reg[14] & 0xff00) | (uint)(left >> 16) & 0xff
                : l.Reg[r];
        }
    }

    private static ulong Wide(Link l, int r) => l.Reg[r] | (ulong)(l.Reg[r == 0 ? 14 : 15] & 0xff) << 16;

    private void Schedule(Link l, ulong at)
    {
        l.Next = at;
        Start(l.Timer, at > Now ? at - Now : 1);
    }

    private const int Advertiser = 2,
        Peripheral = 7;

    private void Event(int n)
    {
        var l = links[n];
        if ((regs[LinkEnable / 4] >> n & 1) == 0)
            return;
        // Bit 31 marks the entry as valid.
        var entry = Word(regs[BlockTable / 4] + 4 * (uint)n);
        if ((entry & 1u << 31) == 0)
            return;
        l.Block = entry & 0x7fffffff;
        switch (l.State)
        {
            case Advertiser:
                Advertise(n, l);
                break;
            case Peripheral:
                Exchange(n, l);
                break;
            default:
                Note("link " + n + " state " + l.State + " has no model");
                break;
        }
    }

    private void Advertise(int n, Link l)
    {
        l.Next += Math.Max(1, Wide(l, 1)) * Slot;
        Anchor(l);
        if (peer != null)
        {
            peer.Send(1, Advertisement(l, 0));
            peer.Send(2, Advertisement(l, 1));
            if (peer.Take(3, out var request) && Deliver(n, l, 38, request))
            {
                connectedAt = Now;
                linkPending |= 1u << n;
                Lines();
                return; // a connection request ends the advertising
            }
        }
        linkPending |= 1u << n;
        Lines();
        Schedule(l, l.Next);
    }

    private byte[] Advertisement(Link l, uint i)
    {
        var kind = Half(l, 22 + 2 * i);
        return Packet((byte)(kind & 15 | (kind & 0x30) << 2), l, i);
    }

    private byte[] Packet(byte head, Link l, uint i)
    {
        var at = Pointer(l, 18, 0x11a, i);
        var body = Enumerable.Range(0, (int)(Half(l, 26 + 2 * i) >> 8)).Select(k => Cpu.LoadByte(at + (uint)k)).ToArray();
        return new[] { head, (byte)body.Length }.Concat(body).ToArray();
    }

    // One packet each way. The event goes on while either side has more to send and a slot pair is left.
    private void Exchange(int n, Link l)
    {
        if (l.End <= l.Next)
        {
            Anchor(l);
            l.Open = true;
            l.End = l.Next + Math.Max(1, Wide(l, 1)) * Slot;
            l.Reg[3] = l.Reg[3] + 1 & 0xffff;
        }
        var more = false;
        if (peer != null && peer.Linked)
        {
            var data = peer.Peek(4);
            if (Deliver(n, l, 42, data ?? new byte[] { 1, 0 }))
            {
                // Only what was delivered: another packet can arrive after the look.
                if (data != null && peer.Take(4, out _))
                    Log("peer", data);
                Half(l, 88, l.Reg[3]);
                var i = Half(l, 14) & 1;
                if ((Byte(l, 0x64 + i) & 1) == 0)
                {
                    var sent = Packet((byte)(Half(l, 26 + 2 * i) & 3), l, i);
                    peer.Send(4, sent);
                    Log("firmware", sent);
                    Byte(l, 0x64 + i, Byte(l, 0x64 + i) | 1);
                    Half(l, 14, Half(l, 14) ^ 1);
                    more = true;
                }
                if (data != null && (data[0] & 3) == 3 && data[2] == 2)
                    peer.End(); // the peer ended the connection
            }
            more |= peer.Peek(4) != null;
        }
        if (more && Now + 4 * Slot < l.End)
            Start(l.Timer, 2 * Slot);
        else
        {
            linkPending |= 1u << n;
            Schedule(l, l.End);
        }
        Lines();
    }

    // Fills the receive buffer that is next in turn. False when the firmware has not emptied it yet.
    private bool Deliver(int n, Link l, uint header, byte[] packet)
    {
        var i = Half(l, 16) & 1;
        var connected = l.State == Peripheral; // only a connection has the flags for full buffers
        if (connected && (Byte(l, 0x66 + i) & 1) != 0)
            return false;
        var at = Pointer(l, 30, 0x11e, i);
        for (var k = 2; k < packet.Length; k++)
            Cpu.StoreByte(at + (uint)k - 2, packet[k]);
        Half(l, header + 2 * i, (uint)packet[0] | (uint)packet[1] << 8);
        Half(l, 56 + 2 * i, 0x100);
        if (connected)
            Byte(l, 0x66 + i, Byte(l, 0x66 + i) | 1);
        Half(l, 16, Half(l, 16) ^ 1);
        linkPending |= 0x100u << n;
        return true;
    }

    // The time of the anchor point. The firmware sets bit 4, reads the time and starts again if the bit went away.
    private void Anchor(Link l)
    {
        l.At = Now;
        Half(l, 0x13e, (uint)l.At & 0xffff);
        Half(l, 0x140, (uint)(l.At >> 16) & 0xfff);
        regs[Select / 4] &= ~0x10u;
    }

    private uint Pointer(Link l, uint low, uint high, uint i) =>
        Half(l, low + 2 * i) | Half(l, high + 2 * i) << 16;

    // The block and the buffers are addresses as the cores see them.
    private uint Word(uint a) => Cpu.LoadByte(a) | (uint)Cpu.LoadByte(a + 1) << 8 | (uint)Cpu.LoadByte(a + 2) << 16 | (uint)Cpu.LoadByte(a + 3) << 24;

    private uint Half(Link l, uint o) => Cpu.LoadByte(l.Block + o) | (uint)Cpu.LoadByte(l.Block + o + 1) << 8;

    private void Half(Link l, uint o, uint v)
    {
        Byte(l, o, v);
        Byte(l, o + 1, v >> 8);
    }

    private uint Byte(Link l, uint o) => Cpu.LoadByte(l.Block + o);

    private void Byte(Link l, uint o, uint v) => Cpu.StoreByte(l.Block + o, (byte)v);

    private void Log(string from, byte[] packet)
    {
        if (packet.Length > 2)
            Note(from + " " + ((packet[0] & 3) == 3 ? "control " + packet[2].ToString("x2") : "data") + " " + packet[1]);
    }

    private void Note(string s)
    {
        if (packets.Count < 4000)
            packets.Add((Now / 1000000.0).ToString("0.0000") + " " + s);
    }

    private class Link
    {
        public readonly uint[] Reg = new uint[32];
        public LimitTimer Timer;
        public ulong Next,
            End,
            At;
        public bool Open;
        public uint Block;
        public int State => (int)(Reg[2] >> 12) & 7;
    }

    // Frames are a 16-bit little-endian length, a kind and a payload. Kinds 1 to 4 carry a link-layer packet:
    // 1 advertisement, 2 scan response, 3 connection request, 4 data. 5 is the virtual time in microseconds from here,
    // and the peer's permission to go on from there. 6 says that the connection is over.
    private class Peer
    {
        public Peer(int port)
        {
            var listener = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, port);
            listener.Start();
            var t = new System.Threading.Thread(() =>
            {
                while (true)
                {
                    var c = listener.AcceptTcpClient();
                    c.NoDelay = true;
                    lock (gate)
                    {
                        inbox.Clear();
                        stream = c.GetStream();
                    }
                    try
                    {
                        while (true)
                        {
                            var h = Read(2);
                            Take(Read(h[0] | h[1] << 8));
                        }
                    }
                    catch (IOException) { }
                    lock (gate)
                    {
                        stream = null;
                        Linked = false;
                        System.Threading.Monitor.PulseAll(gate);
                    }
                    c.Dispose();
                }
            });
            t.IsBackground = true;
            t.Start();
        }

        // Set from the connection request until either side ends the connection. Without it the firmware hears nothing.
        public bool Linked { get; private set; }

        // Virtual time stands still until the peer waits for it, so a busy host cannot make either side late.
        public void Wait(ulong now)
        {
            lock (gate)
            {
                allowed = false;
                Send(5, BitConverter.GetBytes(now));
                while (stream != null && !allowed)
                    System.Threading.Monitor.Wait(gate);
            }
        }

        public void End()
        {
            lock (gate)
            {
                if (!Linked)
                    return;
                Linked = false;
                inbox.Clear();
                Send(6, new byte[0]);
            }
        }

        public void Send(byte kind, byte[] packet)
        {
            lock (gate)
            {
                var n = packet.Length + 1;
                try
                {
                    stream?.Write(new[] { (byte)n, (byte)(n >> 8), kind }.Concat(packet).ToArray());
                }
                catch (IOException) { } // the reading thread sees it too
            }
        }

        public byte[] Peek(byte kind)
        {
            lock (gate)
                return inbox.Count > 0 && inbox.Peek()[0] == kind ? inbox.Peek().Skip(1).ToArray() : null;
        }

        public bool Take(byte kind, out byte[] packet)
        {
            lock (gate)
            {
                packet = Peek(kind);
                if (packet == null)
                    return false;
                inbox.Dequeue();
                Linked |= kind == 3;
                return true;
            }
        }

        private void Take(byte[] frame)
        {
            lock (gate)
                switch (frame[0])
                {
                    case 5:
                        allowed = true;
                        System.Threading.Monitor.PulseAll(gate);
                        break;
                    case 6:
                        Linked = false;
                        inbox.Clear();
                        break;
                    default:
                        inbox.Enqueue(frame);
                        break;
                }
        }

        private byte[] Read(int n)
        {
            var b = new byte[n];
            for (var k = 0; k < n; )
            {
                var got = stream.Read(b, k, n - k);
                if (got == 0)
                    throw new IOException();
                k += got;
            }
            return b;
        }

        private readonly object gate = new object();
        private readonly Queue<byte[]> inbox = new Queue<byte[]>();
        private System.Net.Sockets.NetworkStream stream;
        private bool allowed;
    }

    private readonly IMachine machine;
    private readonly LimitTimer clock;
    private readonly LimitTimer[] alarms = new LimitTimer[16];
    private readonly Link[] links = new Link[Links];
    private readonly uint[] regs = new uint[0x8000];
    private readonly List<string> packets = new List<string>();
    private Peer peer;
    private int port;
    private uint alarmPending,
        linkPending,
        portData;
    private ulong connectedAt;
}
