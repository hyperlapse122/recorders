// Control registers with no modelled effect. A register reads back what was written.
using System.Collections.Generic;
using Antmicro.Renode.Core;
using Antmicro.Renode.Peripherals.Bus;

namespace Antmicro.Renode.Peripherals.Plaud
{
    [AllowedTranslations(AllowedTranslation.ByteToDoubleWord | AllowedTranslation.WordToDoubleWord)]
    public class RegisterFile : IDoubleWordPeripheral, IKnownSize
    {
        public RegisterFile(long size)
        {
            Size = size;
        }

        public long Size { get; }

        public void Reset()
        {
            values.Clear();
        }

        public uint ReadDoubleWord(long offset)
        {
            values.TryGetValue(offset, out var value);
            return value;
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            values[offset] = value;
        }

        private readonly Dictionary<long, uint> values = new Dictionary<long, uint>();
    }
}
