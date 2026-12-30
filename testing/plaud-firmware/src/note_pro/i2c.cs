// I2C controller with the DesignWare register layout, and the chips on its buses.
using System;
using System.Collections.Generic;
using Antmicro.Renode.Core;
using Antmicro.Renode.Core.Structure;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.I2C;

namespace Antmicro.Renode.Peripherals.Plaud
{
    public class I2cController : SimpleContainer<II2CPeripheral>, IDoubleWordPeripheral, IKnownSize
    {
        public I2cController(IMachine machine) : base(machine)
        {
            IRQ = new GPIO();
        }

        public GPIO IRQ { get; }

        public long Size => 0x400;

        public override void Reset()
        {
            Array.Clear(registers, 0, registers.Length);
            received.Clear();
            pending.Clear();
            abort = 0;
            stopped = false;
            IRQ.Unset();
        }

        public uint ReadDoubleWord(long offset)
        {
            switch(offset)
            {
            case 0x10:
                var value = received.Count > 0 ? received.Dequeue() : 0u;
                Update();
                return value;
            case 0x2C:
                return Raw & registers[0x30 / 4];
            case 0x34:
                return Raw;
            case 0x40:
            case 0x54:
                abort = 0;
                stopped = offset == 0x40 ? false : stopped;
                Update();
                return 0;
            case 0x60:
                stopped = false;
                Update();
                return 0;
            case 0x70:
                // Transmit queue empty and not full; the bus is idle between accesses.
                return 0x6u | (received.Count > 0 ? 8u : 0u);
            case 0x78:
                return (uint)received.Count;
            case 0x80:
                return abort;
            case 0x9C:
                return registers[0x6C / 4] & 1;
            }
            return offset < Size ? registers[offset / 4] : 0;
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            if(offset >= Size)
            {
                return;
            }
            registers[offset / 4] = value;
            switch(offset)
            {
            case 0x10:
                Queue(value);
                break;
            case 0x6C:
                if((value & 1) == 0)
                {
                    received.Clear();
                    pending.Clear();
                    abort = 0;
                }
                break;
            }
            Update();
        }

        private void Queue(uint command)
        {
            II2CPeripheral target;
            var address = (int)(registers[1] & 0x3FF);
            if(!TryGetByAddress(address, out target))
            {
                if(missing.Add(address))
                {
                    this.Log(LogLevel.Info, "No chip answers at address 0x{0:X}", address);
                }
                abort = 1;
                stopped = true;
                return;
            }
            if((command & 0x100) != 0)
            {
                if(pending.Count > 0)
                {
                    target.Write(pending.ToArray());
                    pending.Clear();
                }
                received.Enqueue(target.Read(1)[0]);
            }
            else
            {
                pending.Add((byte)command);
            }
            if((command & 0x200) != 0)
            {
                if(pending.Count > 0)
                {
                    target.Write(pending.ToArray());
                    pending.Clear();
                }
                target.FinishTransmission();
                stopped = true;
            }
        }

        private void Update()
        {
            IRQ.Set((Raw & registers[0x30 / 4]) != 0);
        }

        private uint Raw => 0x10u | (received.Count > (int)registers[0x38 / 4] ? 4u : 0u) | (abort != 0 ? 0x40u : 0u) | (stopped ? 0x200u : 0u);

        private readonly uint[] registers = new uint[0x100];
        private readonly Queue<uint> received = new Queue<uint>();
        private readonly List<byte> pending = new List<byte>();
        private readonly HashSet<int> missing = new HashSet<int>();
        private uint abort;
        private bool stopped;
    }

    // A chip with byte registers. The first written byte selects a register, and each access advances it.
    public class RegisterChip : II2CPeripheral
    {
        public RegisterChip()
        {
            Setup();
        }

        public virtual void Reset()
        {
            Array.Clear(Registers, 0, Registers.Length);
            Setup();
        }

        public void Write(byte[] data)
        {
            Pointer = data[0];
            for(var i = 1; i < data.Length; i++)
            {
                WriteRegister(Pointer, data[i]);
                Advance();
            }
        }

        public byte[] Read(int count = 1)
        {
            var result = new byte[count];
            for(var i = 0; i < count; i++)
            {
                result[i] = ReadRegister(Pointer);
                Advance();
            }
            return result;
        }

        public void FinishTransmission()
        {
        }

        public byte Pointer { get; private set; }

        protected virtual void Setup()
        {
        }

        protected virtual void Advance()
        {
            Pointer++;
        }

        protected virtual byte ReadRegister(byte index)
        {
            return Registers[index];
        }

        protected virtual void WriteRegister(byte index, byte value)
        {
            Registers[index] = value;
        }

        protected readonly byte[] Registers = new byte[256];
    }

    // Real-time clock with the register layout of the PCF8563.
    public class RealTimeClock : RegisterChip
    {
        public RealTimeClock(IMachine machine)
        {
            this.machine = machine;
            SetTime(DateTimeOffset.UtcNow.ToUnixTimeSeconds());
        }

        // The clock then advances with the virtual time of the machine.
        public void SetTime(long unixSeconds)
        {
            start = DateTimeOffset.FromUnixTimeSeconds(unixSeconds).UtcDateTime - Elapsed;
        }

        // The clock has its own supply and keeps the time through a restart.
        public override void Reset()
        {
        }

        protected override byte ReadRegister(byte index)
        {
            var now = start + Elapsed;
            switch(index)
            {
            case Seconds:
                return Decimal(now.Second);
            case Seconds + 1:
                return Decimal(now.Minute);
            case Seconds + 2:
                return Decimal(now.Hour);
            case Seconds + 3:
                return Decimal(now.Day);
            case Seconds + 4:
                return (byte)now.DayOfWeek;
            case Seconds + 5:
                return Decimal(now.Month);
            case Year:
                return Decimal(now.Year % 100);
            }
            return base.ReadRegister(index);
        }

        protected override void WriteRegister(byte index, byte value)
        {
            base.WriteRegister(index, value);
            // The driver writes all seven registers in order, so the year completes a time.
            if(index != Year)
            {
                return;
            }
            try
            {
                start = new DateTime(2000 + Number(Year), Number(Seconds + 5, 0x1f), Number(Seconds + 3, 0x3f),
                    Number(Seconds + 2, 0x3f), Number(Seconds + 1, 0x7f), Number(Seconds, 0x7f), DateTimeKind.Utc) - Elapsed;
            }
            catch(ArgumentOutOfRangeException)
            {
                this.Log(LogLevel.Warning, "The clock was set to a time that does not exist");
            }
        }

        private int Number(int index, int mask = 0xff)
        {
            var value = Registers[index] & mask;
            return (value >> 4) * 10 + (value & 0xf);
        }

        private static byte Decimal(int value)
        {
            return (byte)(value / 10 << 4 | value % 10);
        }

        private TimeSpan Elapsed => machine.ElapsedVirtualTime.TimeElapsed.ToTimeSpan();

        private DateTime start;
        private readonly IMachine machine;

        private const byte Seconds = 2;
        private const byte Year = 8;
    }

    // Accelerometer. Counts are 12-bit values, left-aligned in two bytes.
    public class Accelerometer : RegisterChip
    {
        public short X { get; set; }

        public short Y { get; set; }

        public short Z { get; set; } = 1024;

        protected override void Setup()
        {
            Registers[1] = 0x13;
        }

        protected override byte ReadRegister(byte index)
        {
            if(index >= 2 && index <= 7)
            {
                // The lowest bits change between samples, as they do on a real chip.
                noise = noise * 1103515245 + 12345;
                var axis = index < 4 ? X : index < 6 ? Y : Z;
                var value = (ushort)((axis + (int)((noise >> 16) & 3)) << 2);
                if((index & 1) == 0)
                {
                    latched = value;
                    return (byte)value;
                }
                return (byte)(latched >> 8);
            }
            return base.ReadRegister(index);
        }

        private uint noise = 1;
        private ushort latched;
    }

    // Vibration motor driver.
    public class Vibrator : RegisterChip
    {
        public long Pulses { get; private set; }

        protected override void Setup()
        {
            Registers[0x57] = 0x93;
            Registers[0x58] = 0x80;
            Registers[0x64] = 0x80;
        }

        protected override void Advance()
        {
            // The two sample queues keep their address.
            if(Pointer != 0x32 && Pointer != 0x42)
            {
                base.Advance();
            }
        }

        protected override void WriteRegister(byte index, byte value)
        {
            if(index == 0)
            {
                if(value == 0xAA)
                {
                    Reset();
                }
                return;
            }
            if(index == 0x57 || index == 0x58)
            {
                return;
            }
            base.WriteRegister(index, value);
            if(index == 0x09)
            {
                if((value & 1) != 0)
                {
                    Pulses++;
                    this.Log(LogLevel.Info, "Vibration {0}", Pulses);
                }
                Registers[index] = 0;
            }
        }
    }

    // Battery measurement chip. It has 16-bit little-endian registers. The driver
    // writes a battery profile and reads it back through an indirect window.
    public class BatteryGauge : II2CPeripheral
    {
        public int Charge { get; set; } = 80;

        public int Millivolts { get; set; } = 4000;

        public int Milliamps { get; set; } = -30;

        public void Reset()
        {
            Array.Clear(registers, 0, registers.Length);
        }

        public void Write(byte[] data)
        {
            pointer = data[0];
            position = 0;
            if(data.Length >= 3)
            {
                Store(pointer, (ushort)(data[1] | data[2] << 8));
            }
            this.Log(LogLevel.Debug, "Write {0}", BitConverter.ToString(data));
        }

        public byte[] Read(int count = 1)
        {
            var result = new byte[count];
            this.Log(LogLevel.Debug, "Read {0:X2}: {1:X4}", pointer, Value(pointer));
            for(var i = 0; i < count; i++, position++)
            {
                result[i] = (byte)(Value(pointer) >> (position & 1) * 8);
            }
            return result;
        }

        public void FinishTransmission()
        {
            position = 0;
        }

        private void Store(byte index, ushort value)
        {
            registers[index] = value;
            if(index >= FirstProfile && index < SecondProfile)
            {
                profile[index - FirstProfile] = value;
            }
            else if(index >= SecondProfile && index < SecondProfile + 8)
            {
                profile[0x60 + index - SecondProfile] = value;
            }
            else if(index == WindowWriteData)
            {
                profile[(byte)registers[WindowWriteIndex]] = value;
            }
        }

        private ushort Value(byte index)
        {
            switch(index)
            {
            case 0x00:
                return 0x0010;
            case Status:
                return (ushort)(registers[Control] >> 8 == UnlockKey ? 3 : registers[Control] == 0 ? 0 : Running);
            case WindowReadData:
                return profile[(byte)registers[WindowReadIndex]];
            case 0x05:
                return (ushort)(Charge << 8);
            case 0x06:
                return (ushort)((Millivolts / 1000 << 11) + Millivolts % 1000 * 2048 / 1000);
            case 0x07:
                return (ushort)(Math.Abs(Millivolts - 2700) * 19622 / 1800 | (Millivolts < 2700 ? 0x8000 : 0));
            case 0x08:
                return (ushort)(Math.Abs(Milliamps) * 511 * 10 / 1250 | (Milliamps < 0 ? 0x8000 : 0));
            case 0x09:
                return 25;
            }
            return registers[index];
        }

        private readonly ushort[] registers = new ushort[256];
        private readonly ushort[] profile = new ushort[256];
        private byte pointer;
        private int position;

        private const byte Status = 0x11;
        private const byte Control = 0x13;
        private const ushort UnlockKey = 0x37;
        private const ushort Running = 0x10;
        private const byte WindowReadIndex = 0x8c;
        private const byte WindowReadData = 0x8d;
        private const byte WindowWriteIndex = 0x8e;
        private const byte WindowWriteData = 0x8f;
        private const byte FirstProfile = 0xa0;
        private const byte SecondProfile = 0xd0;
    }
}
