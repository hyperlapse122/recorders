// SD Host Controller (standard register layout) with one attached card.
// The card stores its blocks in a host file, so a run can keep its file system.
using System;
using System.Collections.Generic;
using System.IO;
using Antmicro.Renode.Core;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;

namespace Antmicro.Renode.Peripherals.Plaud
{
    public class StorageCard : IDisposable
    {
        public StorageCard(string path, long blocks)
        {
            Blocks = blocks;
            file = new FileStream(path, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
            if(file.Length < blocks * 512)
            {
                file.SetLength(blocks * 512);
            }
        }

        public long Blocks { get; }

        public void Dispose()
        {
            file.Dispose();
        }

        // Returns false when the card does not answer. A long response carries bits 127:8.
        public bool Execute(int index, uint argument, out uint[] response, out byte[] data, out long write)
        {
            data = null;
            write = -1;
            response = new uint[] { Status };
            switch(index)
            {
            case 0:
                state = 0;
                response = null;
                return true;
            case 1:
                state = 1;
                response[0] = 0xC0FF8080;
                return true;
            case 2:
                state = 2;
                response = Long(Cid());
                return true;
            case 3:
                state = 3;
                address = argument >> 16;
                return true;
            case 6:
                if((argument >> 24) == 3)
                {
                    extended[(argument >> 16) & 0xFF] = (byte)(argument >> 8);
                }
                return true;
            case 7:
                state = (argument >> 16) == address ? 4u : 3u;
                return true;
            case 8:
                data = Extended();
                return true;
            case 9:
                response = Long(Csd());
                return true;
            case 10:
                response = Long(Cid());
                return true;
            case 12:
                state = 4;
                return true;
            case 13:
            case 16:
            case 23:
            case 35:
            case 36:
            case 38:
            case 32:
            case 33:
            case 11:
            case 5:
                return true;
            case 17:
            case 18:
                read = argument;
                data = new byte[0];
                return true;
            case 24:
            case 25:
                write = argument;
                return true;
            }
            return false;
        }

        public byte[] Read(int length)
        {
            var result = new byte[length];
            if(read * 512 + length <= file.Length)
            {
                file.Position = read * 512;
                file.ReadExactly(result, 0, length);
            }
            read += length / 512;
            return result;
        }

        public void Write(long block, byte[] data)
        {
            if(block * 512 + data.Length <= file.Length)
            {
                file.Position = block * 512;
                file.Write(data, 0, data.Length);
                file.Flush();
            }
        }

        private static uint[] Long(byte[] register)
        {
            var words = new uint[4];
            // The controller drops the CRC byte and right-aligns the rest.
            for(var i = 0; i < 15; i++)
            {
                words[i / 4] |= (uint)register[14 - i] << (i % 4 * 8);
            }
            return words;
        }

        private byte[] Cid()
        {
            // A synthetic identity. It does not describe a real card.
            return new byte[] { 0x00, 0x01, 0x00, (byte)'E', (byte)'M', (byte)'U', (byte)'0', (byte)'0', (byte)'1', 0x10, 0, 0, 0, 1, 0x4A, 1 };
        }

        private byte[] Csd()
        {
            var csd = new byte[16];
            csd[0] = 0xD0;
            csd[1] = 0x27;
            csd[3] = 0x32;
            csd[4] = 0x0F;
            csd[5] = 0x59;
            csd[6] = 0x03;
            csd[7] = 0xFF;
            csd[8] = 0xFF;
            csd[9] = 0xFF;
            csd[10] = 0xFF;
            csd[11] = 0xE7;
            csd[12] = 0x92;
            csd[13] = 0x40;
            return csd;
        }

        private byte[] Extended()
        {
            var result = (byte[])extended.Clone();
            result[192] = 8;
            result[194] = 2;
            result[196] = 0x57;
            BitConverter.GetBytes((uint)Blocks).CopyTo(result, 212);
            result[224] = 1;
            result[221] = 1;
            result[504] = 1;
            return result;
        }

        private uint Status => (state << 9) | 0x100;

        private readonly FileStream file;
        private readonly byte[] extended = new byte[512];
        private uint state;
        private uint address;
        private long read;
    }

    [AllowedTranslations(AllowedTranslation.ByteToDoubleWord | AllowedTranslation.WordToDoubleWord)]
    public class StorageController : IDoubleWordPeripheral, IWordPeripheral, IBytePeripheral, IKnownSize, IDisposable
    {
        public StorageController(IMachine machine, string path, long blocks)
        {
            bus = machine.GetSystemBus(this);
            card = new StorageCard(path, blocks);
            IRQ = new GPIO();
        }

        public GPIO IRQ { get; }

        public long Size => 0x1000;

        public void Dispose()
        {
            card.Dispose();
        }

        public void Reset()
        {
            Array.Clear(registers, 0, registers.Length);
            buffer = null;
            IRQ.Unset();
        }

        public byte ReadByte(long offset)
        {
            return (byte)(ReadDoubleWord(offset & ~3L) >> (int)((offset & 3) * 8));
        }

        public ushort ReadWord(long offset)
        {
            return (ushort)(ReadDoubleWord(offset & ~3L) >> (int)((offset & 3) * 8));
        }

        public uint ReadDoubleWord(long offset)
        {
            switch(offset)
            {
            case 0x20:
                return PopBuffer();
            case 0x24:
                // Card present, write enabled, lines high.
                var present = 0x01FF0000u;
                if(buffer != null)
                {
                    present |= writing < 0 ? 0x0A06u : 0x0506u;
                }
                return present;
            case 0x40:
                // 200 MHz base clock, 8-bit bus, ADMA2, high speed, SDMA, 3.3 V and 1.8 V.
                return 0x0500C881 | (1u << 18) | (1u << 19) | (1u << 21) | (1u << 22) | (1u << 24) | (1u << 26);
            case 0xFC:
                return 0x00020000;
            }
            return offset < 0x1000 ? registers[offset / 4] : 0;
        }

        public void WriteByte(long offset, byte value)
        {
            Merge(offset, value, 0xFF);
        }

        public void WriteWord(long offset, ushort value)
        {
            Merge(offset, value, 0xFFFF);
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            Store(offset & ~3L, value, 0xFFFFFFFF);
        }

        private void Merge(long offset, uint value, uint mask)
        {
            var shift = (int)((offset & 3) * 8);
            Store(offset & ~3L, value << shift, mask << shift);
        }

        private void Store(long offset, uint value, uint mask)
        {
            var index = offset / 4;
            switch(offset)
            {
            case 0x20:
                PushBuffer(value);
                return;
            case 0x30:
                registers[index] &= ~(value & mask);
                if((registers[index] & 0xFFFF0000) == 0)
                {
                    registers[index] &= ~0x8000u;
                }
                Update();
                return;
            case 0x24:
            case 0x40:
                return;
            }
            registers[index] = (registers[index] & ~mask) | (value & mask);
            switch(offset)
            {
            case 0x00:
                if((mask & 0xFF000000) != 0 && buffer != null && dma)
                {
                    Transfer();
                }
                break;
            case 0x0C:
                if((mask & 0xFF000000) != 0)
                {
                    Command();
                }
                break;
            case 0x2C:
                if((value & mask & 0x01000000) != 0)
                {
                    Reset();
                }
                else
                {
                    if((value & mask & 0x06000000) != 0)
                    {
                        buffer = null;
                    }
                    registers[index] &= 0x00FFFFFF;
                    // The internal clock is stable as soon as it is enabled.
                    registers[index] = (registers[index] & ~2u) | ((registers[index] & 1) << 1);
                }
                break;
            case 0x34:
            case 0x38:
                Update();
                break;
            }
        }

        private void Command()
        {
            var command = registers[3] >> 16;
            var mode = registers[3] & 0xFFFF;
            var index = (int)(command >> 8) & 0x3F;
            var argument = registers[2];
            uint[] response;
            byte[] data;
            long write;
            if(!card.Execute(index, argument, out response, out data, out write))
            {
                this.Log(LogLevel.Info, "Card command {0} (0x{1:X}) has no response", index, argument);
                Raise(0x00018000);
                return;
            }
            this.Log(LogLevel.Debug, "Card command {0} (0x{1:X})", index, argument);
            if(response != null)
            {
                Array.Copy(response, 0, registers, 4, response.Length);
                if(response.Length == 1)
                {
                    // The driver compares the command index that follows a short response.
                    registers[5] = (uint)index;
                }
            }
            Raise(1);
            if((command & 0x20) == 0)
            {
                if((command & 3) == 3)
                {
                    Raise(2);
                }
                return;
            }
            var size = (int)(registers[1] & 0xFFF);
            var blocks = (mode & 0x20) != 0 ? (int)(registers[1] >> 16) : 1;
            var length = size * Math.Max(blocks, 1);
            buffer = write >= 0 ? new byte[length] : data != null && data.Length > 0 ? data : card.Read(length);
            Array.Resize(ref buffer, length);
            writing = write;
            position = 0;
            blockSize = size;
            dma = (mode & 1) != 0;
            if(dma)
            {
                Transfer();
            }
            else
            {
                Raise(writing >= 0 ? 0x10u : 0x20u);
            }
        }

        private void Transfer()
        {
            var select = (registers[10] >> 3) & 3;
            if(select == 0)
            {
                Move(registers[0], buffer.Length);
                return;
            }
            var descriptor = (ulong)registers[0x58 / 4];
            for(var i = 0; i < 65536 && buffer != null; i++)
            {
                var head = bus.ReadDoubleWord(descriptor);
                var target = bus.ReadDoubleWord(descriptor + 4);
                descriptor += 8;
                if((head & 1) == 0)
                {
                    Raise(0x02008000);
                    return;
                }
                var length = (int)(head >> 16);
                switch((head >> 4) & 3)
                {
                case 2:
                    Move(target, length == 0 ? 65536 : length);
                    break;
                case 3:
                    descriptor = target;
                    continue;
                }
                if((head & 2) != 0)
                {
                    return;
                }
            }
        }

        private void Move(ulong address, int length)
        {
            length = Math.Min(length, buffer.Length - position);
            if(writing >= 0)
            {
                bus.ReadBytes(address, length, buffer, position);
            }
            else
            {
                bus.WriteBytes(buffer, address, position, length);
            }
            position += length;
            Finish();
        }

        private uint PopBuffer()
        {
            if(buffer == null || writing >= 0)
            {
                return 0;
            }
            var value = 0u;
            for(var i = 0; i < 4 && position < buffer.Length; i++)
            {
                value |= (uint)buffer[position++] << (8 * i);
            }
            Step();
            return value;
        }

        private void PushBuffer(uint value)
        {
            if(buffer == null || writing < 0)
            {
                return;
            }
            for(var i = 0; i < 4 && position < buffer.Length; i++)
            {
                buffer[position++] = (byte)(value >> (8 * i));
            }
            Step();
        }

        private void Step()
        {
            var write = writing >= 0;
            Finish();
            if(buffer != null && position % blockSize == 0)
            {
                Raise(write ? 0x10u : 0x20u);
            }
        }

        private void Finish()
        {
            if(position < buffer.Length)
            {
                return;
            }
            if(writing >= 0)
            {
                card.Write(writing, buffer);
            }
            buffer = null;
            Raise(2);
        }

        private void Raise(uint status)
        {
            registers[12] |= status & (registers[13] | 0x00008000);
            Update();
        }

        private void Update()
        {
            IRQ.Set((registers[12] & registers[14]) != 0 || ((registers[12] & 0x8000) != 0 && (registers[14] & 0xFFFF0000) != 0));
        }

        private readonly IBusController bus;
        private readonly StorageCard card;
        private readonly uint[] registers = new uint[0x400];
        private byte[] buffer;
        private long writing;
        private int position;
        private int blockSize;
        private bool dma;
    }
}
