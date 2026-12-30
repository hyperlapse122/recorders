// The 32 kHz counter that the application counts seconds with.
using System.Collections.Generic;
using Antmicro.Renode.Core;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.Timers;
using Antmicro.Renode.Time;

namespace Antmicro.Renode.Peripherals.Plaud
{
    public class SecondsCounter : IDoubleWordPeripheral, IKnownSize
    {
        public SecondsCounter(IMachine machine)
        {
            IRQ = new GPIO();
            counter = new ComparingTimer(machine.ClockSource, 32000, this, "counter", uint.MaxValue,
                Direction.Ascending, compare: uint.MaxValue, eventEnabled: true);
            counter.CompareReached += () =>
            {
                reached = true;
                Update();
            };
        }

        public GPIO IRQ { get; }

        public long Size => 0x100;

        public void Reset()
        {
            values.Clear();
            counter.Reset();
            reached = false;
            Update();
        }

        public uint ReadDoubleWord(long offset)
        {
            switch(offset)
            {
            case Status:
                return reached ? CompareFlag : 0;
            case Count:
                return (uint)counter.Value;
            default:
                return Stored(offset);
            }
        }

        // The driver names a register and its new value, and a third write carries it out.
        public void WriteDoubleWord(long offset, uint value)
        {
            values[offset] = value;
            if(offset == Execute)
            {
                Set(Stored(Target), Stored(Value));
            }
        }

        private void Set(long offset, uint value)
        {
            values[offset] = value;
            switch(offset)
            {
            case Control:
                if((value & Restart) != 0)
                {
                    counter.Value = 0;
                }
                counter.Enabled = (value & Enabled) != 0;
                break;
            case Clear:
                reached &= (value & CompareFlag) == 0;
                break;
            case Compare:
                counter.Compare = value;
                break;
            }
            Update();
        }

        private uint Stored(long offset)
        {
            values.TryGetValue(offset, out var value);
            return value;
        }

        private void Update()
        {
            IRQ.Set(reached && (Stored(Control) & Interrupts) == Interrupts);
        }

        private bool reached;
        private readonly Dictionary<long, uint> values = new Dictionary<long, uint>();
        private readonly ComparingTimer counter;

        private const long Control = 0x00;
        private const long Clear = 0x04;
        private const long Status = 0x08;
        private const long Compare = 0x10;
        private const long Count = 0x30;
        private const long Value = 0xf0;
        private const long Target = 0xf4;
        private const long Execute = 0xf8;

        private const uint Enabled = 1 << 0;
        private const uint Restart = 1 << 2;
        private const uint CompareFlag = 1 << 8;
        private const uint Interrupts = 1 << 30 | 1 << 16;
    }
}
