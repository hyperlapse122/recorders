// The channel between the board and the Rust process that owns it.
//
// The board connects to a loopback port and sends a token. After that both sides
// send frames: a kind, a little-endian 32-bit length, and the payload.
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Threading;
using Antmicro.Renode.Core;
using Antmicro.Renode.Exceptions;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.Timers;
using Antmicro.Renode.Peripherals.UART;
using Antmicro.Renode.Time;

namespace Antmicro.Renode.Peripherals.Plaud
{
    // The monitor only finds devices that have an address, so this one takes a word that nothing uses.
    public class HostLink : IDoubleWordPeripheral, IKnownSize
    {
        public HostLink(IMachine machine, IUART radio, IUART console, DisplayPanel panel, PowerInput power,
            Vibrator vibrator, BatteryGauge gauge, AudioProcessors audio)
        {
            this.radio = radio;
            this.panel = panel;
            this.power = power;
            this.vibrator = vibrator;
            this.gauge = gauge;
            this.audio = audio;
            radio.CharReceived += value => radioOutput.WriteByte(value);
            console.CharReceived += value => consoleOutput.WriteByte(value);
            poll = new LimitTimer(machine.ClockSource, 1000, this, "poll", Interval, eventEnabled: true);
            poll.LimitReached += Exchange;
        }

        public long Size => 4;

        public void Reset()
        {
            // The processor may have stopped in the middle of a radio frame or a log line.
            radioOutput.SetLength(0);
            consoleOutput.SetLength(0);
            output.Add(Frame(Restart, new byte[0]));
        }

        public uint ReadDoubleWord(long offset)
        {
            return 0;
        }

        public void WriteDoubleWord(long offset, uint value)
        {
        }

        public void Connect(int port, string token)
        {
            var client = new TcpClient { NoDelay = true };
            try
            {
                client.Connect(IPAddress.Loopback, port);
            }
            catch(SocketException error)
            {
                throw new RecoverableException(string.Format("The host does not listen: {0}", error.Message));
            }
            stream = client.GetStream();
            var greeting = System.Text.Encoding.ASCII.GetBytes(token);
            stream.Write(greeting, 0, greeting.Length);
            new Thread(Receive) { IsBackground = true, Name = "host link receiver" }.Start();
            new Thread(Send) { IsBackground = true, Name = "host link sender" }.Start();
            poll.Enabled = true;
        }

        // Runs in virtual time, so the devices change only between instructions.
        private void Exchange()
        {
            Tuple<byte, byte[]> frame;
            while(received.TryDequeue(out frame))
            {
                Accept(frame.Item1, frame.Item2);
            }
            HoldButton();
            Flush(Radio, radioOutput);
            Flush(Console, consoleOutput);
            if(vibrator.Pulses != pulses)
            {
                pulses = vibrator.Pulses;
                output.Add(Frame(Vibration, BitConverter.GetBytes(pulses)));
            }
            elapsed += Interval;
            if(elapsed % ClockPeriod == 0)
            {
                output.Add(Frame(Clock, BitConverter.GetBytes(elapsed)));
            }
            var now = Tuple.Create(panel.Frames, panel.Visible, panel.Brightness);
            // A picture that takes several writes settles first.
            if(!now.Equals(seen))
            {
                seen = now;
                settle = 5;
            }
            else if(settle > 0 && --settle == 0)
            {
                output.Add(Frame(Screen, panel.Picture()));
            }
        }

        // One finger: a press starts after the release of the one before it.
        private void HoldButton()
        {
            if(held > 0)
            {
                if(--held == 0)
                {
                    power.Pressed = false;
                    released = Release / Interval;
                }
            }
            else if(released > 0)
            {
                released--;
            }
            else if(presses.Count > 0)
            {
                held = presses.Dequeue();
                power.Pressed = true;
            }
        }

        private void Accept(byte kind, byte[] body)
        {
            switch(kind)
            {
            case Radio:
                foreach(var value in body)
                {
                    radio.WriteChar(value);
                }
                break;
            case Button:
                presses.Enqueue(BitConverter.ToUInt16(body, 0) / Interval);
                break;
            case Power:
                power.Plugged = body[0] != 0;
                break;
            case Battery:
                gauge.Charge = body[0];
                break;
            case Sound:
                audio.Hear(body);
                break;
            default:
                this.Log(LogLevel.Warning, "Unknown frame kind {0}", kind);
                break;
            }
        }

        private void Flush(byte kind, MemoryStream source)
        {
            if(source.Length > 0)
            {
                output.Add(Frame(kind, source.ToArray()));
                source.SetLength(0);
            }
        }

        private static byte[] Frame(byte kind, byte[] body)
        {
            var frame = new byte[5 + body.Length];
            frame[0] = kind;
            BitConverter.GetBytes(body.Length).CopyTo(frame, 1);
            body.CopyTo(frame, 5);
            return frame;
        }

        private void Send()
        {
            try
            {
                foreach(var frame in output.GetConsumingEnumerable())
                {
                    stream.Write(frame, 0, frame.Length);
                }
            }
            catch(IOException)
            {
                // The host closed the link and stops this process.
            }
        }

        private void Receive()
        {
            var header = new byte[5];
            while(Fill(header))
            {
                var body = new byte[BitConverter.ToInt32(header, 1)];
                if(!Fill(body))
                {
                    return;
                }
                received.Enqueue(Tuple.Create(header[0], body));
            }
        }

        private bool Fill(byte[] into)
        {
            try
            {
                for(var at = 0; at < into.Length;)
                {
                    var count = stream.Read(into, at, into.Length - at);
                    if(count == 0)
                    {
                        return false;
                    }
                    at += count;
                }
                return true;
            }
            catch(IOException)
            {
                return false;
            }
        }

        private NetworkStream stream;
        private long pulses;
        private long elapsed;
        private int settle;
        private int held;
        private int released;
        private Tuple<long, bool, int> seen;
        private readonly Queue<int> presses = new Queue<int>();
        private readonly MemoryStream radioOutput = new MemoryStream();
        private readonly MemoryStream consoleOutput = new MemoryStream();
        private readonly ConcurrentQueue<Tuple<byte, byte[]>> received = new ConcurrentQueue<Tuple<byte, byte[]>>();
        private readonly BlockingCollection<byte[]> output = new BlockingCollection<byte[]>();
        private readonly LimitTimer poll;
        private readonly IUART radio;
        private readonly DisplayPanel panel;
        private readonly PowerInput power;
        private readonly Vibrator vibrator;
        private readonly BatteryGauge gauge;
        private readonly AudioProcessors audio;

        // In milliseconds.
        private const int Interval = 2;
        private const int Release = 200;
        private const int ClockPeriod = 100;

        // Both directions.
        private const byte Radio = 1;
        // From the board.
        private const byte Console = 2;
        private const byte Screen = 3;
        private const byte Vibration = 4;
        private const byte Restart = 9;
        // The body is the virtual time in milliseconds, which passes slower than real time on a busy host.
        private const byte Clock = 10;
        // To the board.
        // The body is the time in milliseconds that the button stays down.
        private const byte Button = 5;
        private const byte Power = 6;
        private const byte Battery = 7;
        private const byte Sound = 8;
    }
}
