// SPI controller with the DesignWare register layout, and the AMOLED panel that it drives.
using System;
using System.Collections.Generic;
using Antmicro.Renode.Core;
using Antmicro.Renode.Core.Structure;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.SPI;

namespace Antmicro.Renode.Peripherals.Plaud
{
    [AllowedTranslations(AllowedTranslation.ByteToDoubleWord | AllowedTranslation.WordToDoubleWord)]
    public class SpiController : NullRegistrationPointPeripheralContainer<ISPIPeripheral>, IDoubleWordPeripheral, IKnownSize
    {
        public SpiController(IMachine machine) : base(machine)
        {
            IRQ = new GPIO();
        }

        public GPIO IRQ { get; }

        public long Size => 0x400;

        public override void Reset()
        {
            Array.Clear(registers, 0, registers.Length);
            received.Clear();
            IRQ.Unset();
        }

        public uint ReadDoubleWord(long offset)
        {
            switch(offset)
            {
            case 0x24:
                return (uint)received.Count;
            case 0x28:
                // Not busy; transmit queue empty and not full.
                return 6u | (received.Count > 0 ? 8u : 0u);
            case 0x30:
                return Raw & registers[0x2C / 4];
            case 0x34:
                return Raw;
            }
            if(offset >= 0x60 && offset < 0xF0)
            {
                var value = received.Count > 0 ? received.Dequeue() : 0u;
                Update();
                return value;
            }
            return registers[offset / 4];
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            if(offset >= 0x60 && offset < 0xF0)
            {
                Exchange(value);
                return;
            }
            registers[offset / 4] = value;
            if(offset == 0x08 && (value & 1) == 0)
            {
                received.Clear();
            }
            var receiveOnly = (registers[0] >> 8 & 3) == 2;
            if(offset == 0x10 && receiveOnly && (registers[2] & 1) != 0)
            {
                Exchange(0);
            }
            Update();
        }

        private void Exchange(uint value)
        {
            if((registers[2] & 1) == 0)
            {
                return;
            }
            var bits = (int)(registers[0] >> 16 & 0x1F) + 1;
            var result = 0u;
            if(RegisteredPeripheral != null)
            {
                for(var shift = bits <= 8 ? 0 : (bits - 1) / 8 * 8; shift >= 0; shift -= 8)
                {
                    result = result << 8 | RegisteredPeripheral.Transmit((byte)(value >> shift));
                }
            }
            // Mode 1 only transmits.
            if((registers[0] >> 8 & 3) != 1 && received.Count < 64)
            {
                received.Enqueue(result);
            }
            Update();
        }

        private void Update()
        {
            IRQ.Set((Raw & registers[0x2C / 4]) != 0);
        }

        private uint Raw => 1u | (received.Count > (int)registers[0x1C / 4] ? 0x10u : 0u);

        private readonly uint[] registers = new uint[0x100];
        private readonly Queue<uint> received = new Queue<uint>();
    }

    // 120 x 240 RGB565 panel with the standard display command set. The first column has address 4.
    public class DisplayPanel : ISPIPeripheral
    {
        public DisplayPanel(GpioPort dataSelect, int dataPad, GpioPort select, int selectPad, GpioPort restart, int restartPad,
            GpioPort serial, int clockPad, int dataPadOut, uint identity)
        {
            this.identity = identity;
            this.dataPadOut = dataPadOut;
            dataSelect.Driven += (pad, level) =>
            {
                if(pad == dataPad)
                {
                    data = level;
                }
            };
            select.Driven += (pad, level) =>
            {
                if(pad == selectPad)
                {
                    selected = !level;
                    shifted = 0;
                    bits = 0;
                    answer = -1;
                }
            };
            restart.Driven += (pad, level) =>
            {
                if(pad == restartPad && !level)
                {
                    Reset();
                }
            };
            serial.Driven += (pad, level) =>
            {
                if(pad == clockPad)
                {
                    Clock(level, serial);
                }
            };
            serial.Sampled = pad => pad == dataPadOut && answer >= 0 ? (bool?)((identity >> answer & 1) != 0) : null;
        }

        public const int Width = 120;
        public const int Height = 240;

        public bool On { get; private set; }

        public int Brightness { get; private set; }

        // Complete frame writes since reset.
        public long Frames { get; private set; }

        public void Reset()
        {
            Array.Clear(pixels, 0, pixels.Length);
            On = false;
            awake = false;
            Brightness = 0;
            command = 0;
            page = 0;
            left = top = 0;
            right = Width - 1;
            bottom = Height - 1;
            parameters.Clear();
        }

        public byte Transmit(byte value)
        {
            if(!data)
            {
                command = value;
                parameters.Clear();
                Execute();
                return 0;
            }
            if(command == 0x2C || command == 0x3C)
            {
                Pixel(value);
                return 0;
            }
            parameters.Add(value);
            switch(command)
            {
            case 0x2A:
                if(parameters.Count == 4)
                {
                    left = (parameters[0] << 8 | parameters[1]) - FirstColumn;
                    right = (parameters[2] << 8 | parameters[3]) - FirstColumn;
                }
                break;
            case 0x2B:
                if(parameters.Count == 4)
                {
                    top = parameters[0] << 8 | parameters[1];
                    bottom = parameters[2] << 8 | parameters[3];
                }
                break;
            case 0x51:
                if(page == 0)
                {
                    Brightness = value;
                }
                break;
            case 0xFE:
                page = value;
                break;
            }
            return 0;
        }

        public void FinishTransmission()
        {
        }

        public bool Visible => On && awake;

        // The visibility, the brightness, and the visible pixels as RGB565, high byte first.
        public byte[] Picture()
        {
            var picture = new byte[2 + 2 * pixels.Length];
            picture[0] = (byte)(Visible ? 1 : 0);
            picture[1] = (byte)Brightness;
            for(var i = 0; i < pixels.Length; i++)
            {
                var pixel = Visible ? pixels[i] : (ushort)0;
                picture[2 + 2 * i] = (byte)(pixel >> 8);
                picture[3 + 2 * i] = (byte)pixel;
            }
            return picture;
        }

        private void Execute()
        {
            switch(command)
            {
            case 0x10:
                awake = false;
                break;
            case 0x11:
                awake = true;
                break;
            case 0x28:
                On = false;
                break;
            case 0x29:
                On = true;
                break;
            case 0x2C:
                column = left;
                row = top;
                half = -1;
                break;
            }
        }

        private void Pixel(byte value)
        {
            if(half < 0)
            {
                half = value;
                return;
            }
            if(column >= 0 && column < Width && row >= 0 && row < Height)
            {
                pixels[row * Width + column] = (ushort)(half << 8 | value);
            }
            half = -1;
            if(++column > right)
            {
                column = left;
                if(++row > bottom)
                {
                    row = top;
                    Frames++;
                }
            }
        }

        // The firmware reads the identity with pads before it starts the SPI controller.
        private void Clock(bool level, GpioPort serial)
        {
            if(!selected)
            {
                return;
            }
            if(level)
            {
                if(bits < 8)
                {
                    shifted = shifted << 1 | (serial.GetOutput(dataPadOut) ? 1 : 0);
                    bits++;
                    if(bits == 8 && shifted == 0x04)
                    {
                        answer = 24;
                    }
                }
                else if(answer > 0)
                {
                    answer--;
                }
            }
        }

        private const int FirstColumn = 4;

        private readonly uint identity;
        private readonly int dataPadOut;
        private readonly ushort[] pixels = new ushort[Width * Height];
        private readonly List<byte> parameters = new List<byte>();
        private bool data;
        private bool selected;
        private bool awake;
        private byte command;
        private byte page;
        private int left;
        private int right = Width - 1;
        private int top;
        private int bottom = Height - 1;
        private int column;
        private int row;
        private int half = -1;
        private int shifted;
        private int bits;
        private int answer = -1;
    }
}
