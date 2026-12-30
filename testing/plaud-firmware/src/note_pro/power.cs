// Inputs of the power management block: external power and the multi-function button.
// The ROM reads the level register. The charger chip and one pad share the state of external power.
using System;
using Antmicro.Renode.Core;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;

namespace Antmicro.Renode.Peripherals.Plaud
{
    public class PowerInput : IDoubleWordPeripheral, IKnownSize
    {
        public PowerInput(IMachine machine, Charger charger, GpioPort port, int pad)
        {
            this.charger = charger;
            this.port = port;
            this.pad = pad;
            port.SetIdle(pad, false);
            Inserted = new GPIO();
            Removed = new GPIO();
            Button = new GPIO();
        }

        public GPIO Inserted { get; }

        public GPIO Removed { get; }

        public GPIO Button { get; }

        public bool Pressed
        {
            get
            {
                return pressed;
            }
            set
            {
                if(pressed == value)
                {
                    return;
                }
                pressed = value;
                Button.Blink();
            }
        }

        public long Size => 0x10;

        public bool Plugged
        {
            get
            {
                return plugged;
            }
            set
            {
                if(plugged == value)
                {
                    return;
                }
                plugged = value;
                charger.Plugged = value;
                port.SetIdle(pad, value);
                (value ? Inserted : Removed).Blink();
            }
        }

        public void Reset()
        {
            Inserted.Unset();
            Removed.Unset();
            Button.Unset();
        }

        public uint ReadDoubleWord(long offset)
        {
            return offset == 0 ? (plugged ? 1u : 0u) | (pressed ? 2u : 0u) : 0u;
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            this.Log(LogLevel.Warning, "Ignored write of 0x{0:X} to 0x{1:X}", value, offset);
        }

        private readonly Charger charger;
        private readonly GpioPort port;
        private readonly int pad;
        private bool plugged;
        private bool pressed;
    }
}
