// DMA controller with 16 channels. A transfer moves its data at once and reports completion after a delay.
using System;
using System.Collections.Generic;
using Antmicro.Renode.Core;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Time;

namespace Antmicro.Renode.Peripherals.Plaud
{
    public class DmaController : IDoubleWordPeripheral, IKnownSize, INumberedGPIOOutput
    {
        public DmaController(IMachine machine)
        {
            this.machine = machine;
            bus = machine.GetSystemBus(this);
            var connections = new Dictionary<int, IGPIO>();
            for(var i = 0; i < Channels; i++)
            {
                connections[i] = new GPIO();
            }
            Connections = connections;
        }

        public IReadOnlyDictionary<int, IGPIO> Connections { get; }

        public long Size => 0x800;

        public void Reset()
        {
            Array.Clear(registers, 0, registers.Length);
            Array.Clear(raw, 0, raw.Length);
            Array.Clear(mask, 0, mask.Length);
            enabled = 0;
            // A transfer from before the reset must not complete a later one.
            for(var channel = 0; channel < generation.Length; channel++)
            {
                generation[channel]++;
            }
            Update();
        }

        public uint ReadDoubleWord(long offset)
        {
            if(offset >= 0x2C0 && offset < 0x2E8)
            {
                return raw[(offset - 0x2C0) / 8];
            }
            if(offset >= 0x2E8 && offset < 0x310)
            {
                var kind = (offset - 0x2E8) / 8;
                return raw[kind] & mask[kind];
            }
            if(offset >= 0x310 && offset < 0x338)
            {
                return Spread(mask[(offset - 0x310) / 8]);
            }
            if(offset == 0x3A0)
            {
                return Spread(enabled);
            }
            var channel = Channel(offset);
            if(channel >= 0 && (offset - Base(channel)) == 0x40)
            {
                // The channel queue is empty whenever the channel is idle.
                return registers[offset / 4] | 2u | ((enabled >> channel & 1) == 0 ? 1u : 0u);
            }
            return registers[offset / 4];
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            if(offset >= 0x310 && offset < 0x338)
            {
                var kind = (offset - 0x310) / 8;
                mask[kind] = Masked(mask[kind], value);
                Update();
                return;
            }
            if(offset >= 0x338 && offset < 0x360)
            {
                raw[(offset - 0x338) / 8] &= ~value;
                Update();
                return;
            }
            if(offset == 0x3A0)
            {
                var before = enabled;
                enabled = Masked(enabled, value);
                for(var i = 0; i < Channels; i++)
                {
                    var bit = 1u << i;
                    if((before & bit) != (enabled & bit))
                    {
                        generation[i]++;
                        if((enabled & bit) != 0)
                        {
                            Start(i, generation[i]);
                        }
                    }
                }
                return;
            }
            registers[offset / 4] = value;
        }

        private void Start(int channel, int run)
        {
            var origin = Base(channel) / 4;
            var control = registers[origin + 6];
            var source = 1 << (int)(control >> 4 & 7);
            var target = 1 << (int)(control >> 1 & 7);
            var length = (int)(registers[origin + 7] & 0xFFFF) * source;
            var from = registers[origin];
            var to = registers[origin + 2];
            var fixedSource = (control >> 9 & 3) >= 2;
            var fixedTarget = (control >> 7 & 3) >= 2;
            this.Log(LogLevel.Debug, "Channel {0}: 0x{1:X} to 0x{2:X}, {3} bytes, control 0x{4:X}", channel, from, to, length, control);
            var data = new byte[length];
            if(fixedSource)
            {
                for(var i = 0; i < length; i += source)
                {
                    Unpack(data, i, source, Load(from, source));
                }
            }
            else
            {
                bus.ReadBytes(from, length, data, 0);
                registers[origin] = from + (uint)length;
            }
            if(fixedTarget)
            {
                for(var i = 0; i + target <= length; i += target)
                {
                    Store(to, target, Pack(data, i, target));
                }
            }
            else
            {
                bus.WriteBytes(data, to);
                registers[origin + 2] = to + (uint)length;
            }
            // About 5 MB/s for a peripheral and 50 MB/s for memory.
            var flow = control >> 20 & 7;
            var microseconds = 1 + length / (flow == 0 ? 50 : 5);
            machine.ScheduleAction(TimeInterval.FromMicroseconds((ulong)microseconds), _ => Complete(channel, run, control, origin));
        }

        private void Complete(int channel, int run, uint control, long origin)
        {
            if(generation[channel] != run)
            {
                return;
            }
            var bit = 1u << channel;
            if((control & 1) != 0)
            {
                raw[1] |= bit;
            }
            var next = registers[origin + 4] & ~3u;
            if((control & (3u << 27)) != 0 && next != 0)
            {
                registers[origin] = bus.ReadDoubleWord(next);
                registers[origin + 2] = bus.ReadDoubleWord(next + 4);
                registers[origin + 4] = bus.ReadDoubleWord(next + 8);
                registers[origin + 6] = bus.ReadDoubleWord(next + 12);
                registers[origin + 7] = bus.ReadDoubleWord(next + 16);
                Update();
                Start(channel, run);
                return;
            }
            enabled &= ~bit;
            generation[channel]++;
            raw[0] |= bit;
            Update();
        }

        private uint Load(uint address, int width)
        {
            return width == 1 ? bus.ReadByte(address) : width == 2 ? bus.ReadWord(address) : bus.ReadDoubleWord(address);
        }

        private void Store(uint address, int width, uint value)
        {
            switch(width)
            {
            case 1:
                bus.WriteByte(address, (byte)value);
                break;
            case 2:
                bus.WriteWord(address, (ushort)value);
                break;
            default:
                bus.WriteDoubleWord(address, value);
                break;
            }
        }

        private static uint Pack(byte[] data, int index, int width)
        {
            var value = 0u;
            for(var i = 0; i < width; i++)
            {
                value |= (uint)data[index + i] << (8 * i);
            }
            return value;
        }

        private static void Unpack(byte[] data, int index, int width, uint value)
        {
            for(var i = 0; i < width; i++)
            {
                data[index + i] = (byte)(value >> (8 * i));
            }
        }

        private void Update()
        {
            var lines = 0u;
            for(var i = 0; i < raw.Length; i++)
            {
                lines |= raw[i] & mask[i];
            }
            for(var i = 0; i < Channels; i++)
            {
                Connections[i].Set((lines >> i & 1) != 0);
            }
        }

        // Channels 0 to 7 use bits 0 to 7, and channels 8 to 15 use bits 16 to 23.
        // The byte above each group selects the bits that a write changes.
        private static uint Masked(uint old, uint value)
        {
            var select = (value >> 8 & 0xFF) | (value >> 16 & 0xFF00);
            var bits = (value & 0xFF) | (value >> 8 & 0xFF00);
            return (old & ~select) | (bits & select);
        }

        private static uint Spread(uint bits)
        {
            return (bits & 0xFF) | (bits & 0xFF00) << 8;
        }

        private static long Base(int channel)
        {
            return channel * 0x58 + (channel < 8 ? 0 : 0x140);
        }

        private static int Channel(long offset)
        {
            if(offset < 0x2C0)
            {
                return (int)(offset / 0x58);
            }
            return offset >= 0x400 && offset < 0x6C0 ? (int)((offset - 0x400) / 0x58) + 8 : -1;
        }

        private const int Channels = 16;

        private readonly IMachine machine;
        private readonly IBusController bus;
        private readonly uint[] registers = new uint[0x200];
        // Transfer, block, source, target, error.
        private readonly uint[] raw = new uint[5];
        private readonly uint[] mask = new uint[5];
        private readonly int[] generation = new int[Channels];
        private uint enabled;
    }
}
