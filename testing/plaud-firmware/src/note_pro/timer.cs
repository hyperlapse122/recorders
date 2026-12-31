// Eight hardware timers that count down in microseconds.
//
// The firmware selects the divider that makes a 1 MHz count for every timer it creates.
using System;
using System.Collections.Generic;
using System.Linq;
using Antmicro.Renode.Core;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.Timers;
using Antmicro.Renode.Time;

namespace Antmicro.Renode.Peripherals.Plaud
{
    public class HardwareTimers : IDoubleWordPeripheral, IKnownSize, INumberedGPIOOutput
    {
        public HardwareTimers(IMachine machine)
        {
            timers = Enumerable.Range(0, Count).Select(_ => new Channel(machine, this)).ToArray();
            Connections = Enumerable.Range(0, Count).ToDictionary(n => n, n => (IGPIO)timers[n].IRQ);
        }

        public IReadOnlyDictionary<int, IGPIO> Connections { get; }

        public long Size => 0x100;

        public void Reset()
        {
            foreach(var timer in timers)
            {
                timer.Reset();
            }
        }

        public uint ReadDoubleWord(long offset)
        {
            if(offset < Count * Stride)
            {
                return timers[offset / Stride].Read(offset % Stride);
            }
            if(offset >= SecondLoad && offset < SecondLoad + Count * 4)
            {
                return timers[(offset - SecondLoad) / 4].High;
            }
            switch(offset)
            {
            case Status:
                return Mask(timer => timer.Pending);
            case EndOfInterrupt:
                foreach(var timer in timers)
                {
                    timer.Acknowledge();
                }
                return 0;
            case RawStatus:
                return Mask(timer => timer.Expired);
            default:
                this.Log(LogLevel.Warning, "Read of unknown register 0x{0:X}", offset);
                return 0;
            }
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            if(offset < Count * Stride)
            {
                timers[offset / Stride].Write(offset % Stride, value);
            }
            else if(offset >= SecondLoad && offset < SecondLoad + Count * 4)
            {
                timers[(offset - SecondLoad) / 4].High = value;
            }
            else
            {
                this.Log(LogLevel.Warning, "Write of 0x{1:X} to unknown register 0x{0:X}", offset, value);
            }
        }

        private uint Mask(Func<Channel, bool> matches)
        {
            return (uint)Enumerable.Range(0, Count).Where(n => matches(timers[n])).Sum(n => 1L << n);
        }

        private readonly Channel[] timers;

        private const int Count = 8;
        private const int Stride = 0x14;
        private const long Status = 0xa0;
        private const long EndOfInterrupt = 0xa4;
        private const long RawStatus = 0xa8;
        private const long SecondLoad = 0xb0;

        private class Channel
        {
            public Channel(IMachine machine, IPeripheral parent)
            {
                IRQ = new GPIO();
                counter = new LimitTimer(machine.ClockSource, 1000000, parent, "timer", uint.MaxValue, Direction.Descending, eventEnabled: true);
                counter.LimitReached += Expire;
            }

            public GPIO IRQ { get; }

            public bool Expired { get; private set; }

            public bool Pending => Expired && (control & Masked) == 0;

            // The high time of a pulse-width output. No output is modelled.
            public uint High { get; set; }

            public void Reset()
            {
                counter.Reset();
                load = control = High = 0;
                Acknowledge();
            }

            public void Acknowledge()
            {
                Expired = false;
                IRQ.Unset();
            }

            public uint Read(long register)
            {
                switch(register)
                {
                case 0x00:
                    return load;
                case 0x04:
                    return (control & Enabled) == 0 ? 0 : (uint)Math.Min(counter.Value, counter.Limit - 1);
                case 0x08:
                    return control;
                case 0x0c:
                    Acknowledge();
                    return 0;
                default:
                    return Pending ? 1u : 0;
                }
            }

            public void Write(long register, uint value)
            {
                if(register == 0x00)
                {
                    // A running counter takes a new load value when it next expires.
                    load = value;
                    return;
                }
                if(register != 0x08)
                {
                    return;
                }
                var starts = (~control & value & Enabled) != 0;
                control = value;
                if(starts)
                {
                    counter.Limit = (ulong)load + 1;
                    counter.ResetValue();
                }
                counter.Enabled = (control & Enabled) != 0;
                IRQ.Set(Pending);
            }

            private void Expire()
            {
                counter.Limit = (control & Periodic) != 0 ? (ulong)load + 1 : uint.MaxValue;
                Expired = true;
                IRQ.Set(Pending);
            }

            private uint load;
            private uint control;

            private readonly LimitTimer counter;

            private const uint Enabled = 1;
            private const uint Periodic = 2;
            private const uint Masked = 4;
        }
    }
}
