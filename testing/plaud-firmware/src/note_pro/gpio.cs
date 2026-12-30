// GPIO ports, and the chips that the firmware drives with single pads.
using System;
using System.Collections.Generic;
using Antmicro.Renode.Core;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.CPU;

namespace Antmicro.Renode.Peripherals.Plaud
{
    // One 32-pad port. Inputs keep the level that the board gives them. Interrupt lines are per pad.
    public class GpioPort : IDoubleWordPeripheral, IKnownSize, INumberedGPIOOutput, IGPIOReceiver
    {
        public GpioPort(IMachine machine, uint inputs = 0xFFFFFFFF)
        {
            this.machine = machine;
            idle = inputs;
            level = inputs;
            var connections = new Dictionary<int, IGPIO>();
            for(var i = 0; i < 32; i++)
            {
                connections[i] = new GPIO();
            }
            Connections = connections;
        }

        // Pads 0 to 31 carry the interrupt lines.
        public IReadOnlyDictionary<int, IGPIO> Connections { get; }

        public event Action<int, bool> Driven;

        // Lets a chip answer on a pad with timed levels.
        public Func<int, bool?> Sampled { get; set; }

        public long Size => 0x100;

        public void Reset()
        {
            Array.Clear(registers, 0, registers.Length);
            level = idle;
            status = 0;
            Update();
        }

        public void OnGPIO(int number, bool value)
        {
            SetPad(number, value);
        }

        // Changes a level that the board keeps through a restart.
        public void SetIdle(int number, bool value)
        {
            idle = value ? idle | 1u << number : idle & ~(1u << number);
            SetPad(number, value);
        }

        public void SetPad(int number, bool value)
        {
            var bit = 1u << number;
            var old = (level & bit) != 0;
            if(old == value)
            {
                return;
            }
            level ^= bit;
            var both = (registers[0x68 / 4] & bit) != 0;
            var rising = (registers[0x3C / 4] & bit) != 0;
            var edge = (registers[0x38 / 4] & bit) != 0;
            if((edge || both) && (registers[0x30 / 4] & bit) != 0 && (both || rising == value))
            {
                status |= bit;
            }
            Update();
        }

        public bool GetOutput(int number)
        {
            return ((registers[0] & registers[1]) >> number & 1) != 0;
        }

        public uint ReadDoubleWord(long offset)
        {
            switch(offset)
            {
            case 0x40:
                return Status & ~registers[0x34 / 4];
            case 0x44:
                return Status;
            case 0x50:
                return Input();
            }
            return registers[offset / 4];
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            var before = registers[0] & registers[1];
            var direction = registers[1];
            if(offset == 0x4C)
            {
                status &= ~value;
                Update();
                return;
            }
            registers[offset / 4] = value;
            if(offset == 0 || offset == 4)
            {
                var changed = (before ^ (registers[0] & registers[1])) | (direction ^ registers[1]);
                for(var i = 0; changed != 0; i++, changed >>= 1)
                {
                    if((changed & 1) != 0 && Driven != null)
                    {
                        // A pad that is not driven floats to its pull-up.
                        Driven(i, (registers[1] >> i & 1) == 0 || (registers[0] >> i & 1) != 0);
                    }
                }
            }
            Update();
        }

        private uint Input()
        {
            var value = (level & ~registers[1]) | (registers[0] & registers[1]);
            if(Sampled == null)
            {
                return value;
            }
            for(var i = 0; i < 32; i++)
            {
                var sample = (registers[1] >> i & 1) == 0 ? Sampled(i) : null;
                if(sample.HasValue)
                {
                    value = value & ~(1u << i) | (sample.Value ? 1u << i : 0);
                }
            }
            return value;
        }

        private uint Status
        {
            get
            {
                var active = level ^ ~registers[0x3C / 4];
                var levels = active & ~registers[0x38 / 4] & ~registers[0x68 / 4] & registers[0x30 / 4];
                return status | levels;
            }
        }

        private void Update()
        {
            var lines = Status & ~registers[0x34 / 4] & registers[0x30 / 4];
            for(var i = 0; i < 32; i++)
            {
                Connections[i].Set((lines >> i & 1) != 0);
            }
        }

        private readonly IMachine machine;
        private readonly uint[] registers = new uint[0x40];
        private uint idle;
        private uint level;
        private uint status;
    }

    // Charger with a single-wire interface. Pulse widths carry the bits:
    // about 2 us is 0, 7 us is 1, 28 us starts or stops a frame, and 110 us resets the interface.
    public class Charger : IExternal
    {
        public Charger(IMachine machine, GpioPort port, int pad)
        {
            this.machine = machine;
            this.pad = pad;
            registers[8] = 0xA0;
            port.Driven += Drive;
            port.Sampled = Sample;
        }

        public bool Plugged { get; set; }

        private double Now
        {
            get
            {
                ICPU current;
                if(machine.SystemBus.TryGetCurrentCPU(out current))
                {
                    var cpu = current as BaseCPU;
                    if(cpu != null)
                    {
                        cpu.SyncTime();
                    }
                }
                return machine.ElapsedVirtualTime.TimeElapsed.TotalMicroseconds;
            }
        }

        private void Drive(int number, bool level)
        {
            if(number != pad)
            {
                return;
            }
            var now = Now;
            if(!level)
            {
                fell = now;
                return;
            }
            if(fell < 0)
            {
                return;
            }
            var width = now - fell;
            fell = -1;
            if(width > 60)
            {
                state = State.Idle;
            }
            else if(width > 15)
            {
                state = state == State.Idle ? State.Address : State.Idle;
                bits = 0;
                shift = 0;
                answers.Clear();
            }
            else if(state != State.Idle)
            {
                Bit(width > 4.5 ? 1 : 0, now);
            }
        }

        private void Bit(int bit, double now)
        {
            if(state == State.Read)
            {
                // The host sends the parity of the last byte before the next one.
                Send(registers[index++ & 15], now);
                return;
            }
            shift = shift << 1 | bit;
            bits++;
            if(state == State.Address && bits == 8)
            {
                // 100, four register bits, and the direction.
                index = shift >> 1 & 15;
                bits = 0;
                var read = (shift & 1) != 0;
                shift = 0;
                answers.Clear();
                Answer(1, now + 10);
                if(read)
                {
                    state = State.Read;
                    Send(registers[index++], now + 30);
                }
                else
                {
                    state = State.Write;
                }
            }
            else if(state == State.Write && bits == 8)
            {
                var value = (byte)shift;
                if(index != 8)
                {
                    registers[index & 15] = value;
                }
                index++;
                bits = 0;
                shift = 0;
                var parity = 0;
                for(var i = 0; i < 8; i++)
                {
                    parity ^= value >> i & 1;
                }
                answers.Clear();
                Answer(parity, now + 10);
            }
        }

        private void Send(byte value, double at)
        {
            if(state == State.Read && at == Now)
            {
                answers.Clear();
            }
            for(var i = 7; i >= 0; i--, at += Period)
            {
                Answer(value >> i & 1, at + 10);
            }
        }

        private void Answer(int bit, double at)
        {
            answers.Add(Tuple.Create(at, at + (bit == 1 ? 14.0 : 3.0)));
        }

        private bool? Sample(int number)
        {
            if(number != pad)
            {
                return null;
            }
            var now = Now;
            foreach(var answer in answers)
            {
                if(now >= answer.Item1 && now < answer.Item2)
                {
                    return false;
                }
            }
            return state == State.Idle ? !Plugged : true;
        }

        private const double Period = 40;

        private enum State
        {
            Idle,
            Address,
            Read,
            Write,
        }

        private readonly IMachine machine;
        private readonly int pad;
        private readonly byte[] registers = new byte[16];
        private readonly List<Tuple<double, double>> answers = new List<Tuple<double, double>>();
        private State state;
        private double fell = -1;
        private int bits;
        private int shift;
        private int index;
    }
}
