// The two audio processors, seen from the application processor.
//
// Renode has no core for these processors, so their programs do not run. This
// model takes part in the shared-memory protocol instead: it reports that both
// processors are ready, reads the commands of the application, and answers them.
// While a recording stream runs it delivers one encoded Opus frame every 20 ms.
// The host supplies those frames; without them the microphones hear silence.
using System;
using System.Collections.Generic;
using Antmicro.Renode.Core;
using Antmicro.Renode.Logging;
using Antmicro.Renode.Peripherals.Bus;
using Antmicro.Renode.Peripherals.Timers;
using Antmicro.Renode.Time;

namespace Antmicro.Renode.Peripherals.Plaud
{
    public class AudioProcessors : IDoubleWordPeripheral, IKnownSize
    {
        public AudioProcessors(IMachine machine, uint shared)
        {
            this.machine = machine;
            bus = machine.GetSystemBus(this);
            control = shared;
            recorder = shared + 0x4000;
            IRQ = new GPIO();
            clock = new LimitTimer(machine.ClockSource, 1000, this, "frames", 20, eventEnabled: true);
            clock.LimitReached += DeliverFrame;
        }

        public GPIO IRQ { get; }

        public long Size => 0x400;

        // Queues sound for the microphones. Each 82-byte record is the signed 16-bit peak
        // level of 20 ms of sound and its Opus frame of 80 bytes (32 kbit/s).
        public void Hear(byte[] sound)
        {
            if(sound.Length % (LevelSize + FrameSize) != 0)
            {
                this.Log(LogLevel.Warning, "The sound does not hold whole 82-byte records");
                return;
            }
            for(var at = 0; at < sound.Length; at += LevelSize + FrameSize)
            {
                var record = new byte[LevelSize + FrameSize];
                Array.Copy(sound, at, record, 0, record.Length);
                records.Enqueue(record);
            }
        }

        public void Reset()
        {
            registers.Clear();
            controlFlags = 0;
            recorderFlags = 0;
            controlRunning = false;
            recorderRunning = false;
            recorderHeld = true;
            clock.Reset();
            IRQ.Unset();
        }

        // Bit 0 holds the control processor in reset, and bit 4 the recording processor.
        public void HoldInReset(uint lines)
        {
            Start(ref controlRunning, (lines & 1) == 0, StartControl);
            recorderHeld = (lines & 0x10) != 0;
            RunRecorder();
        }

        public uint ReadDoubleWord(long offset)
        {
            switch(offset)
            {
            case ControlQueue:
                return controlFlags & 1;
            case ControlMailbox:
                return controlFlags >> 1 & 1;
            case ControlMessage:
                return controlFlags >> 2 & 1;
            case RecorderFlags:
                return recorderFlags;
            }
            registers.TryGetValue(offset, out var value);
            return value;
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            switch(offset)
            {
            case ControlAcknowledge:
                controlFlags &= ~value;
                Update();
                return;
            case RecorderFlags:
                recorderFlags &= ~value;
                Update();
                return;
            case ControlTrigger:
                foreach(var item in Take(control))
                {
                    ControlCommand(item.Item2);
                }
                return;
            case RecorderTrigger:
                foreach(var item in Take(recorder))
                {
                    this.Log(LogLevel.Info, "Recorder command {0:X8} {1}", item.Item1, BitConverter.ToString(item.Item2));
                }
                return;
            }
            registers[offset] = value;
            if(offset == RecorderStall)
            {
                RunRecorder();
            }
        }

        // The application stalls the recording processor after a recording. The processor
        // starts from the beginning for the next one.
        private void RunRecorder()
        {
            registers.TryGetValue(RecorderStall, out var stall);
            Start(ref recorderRunning, !recorderHeld && (stall & 1) == 0, StartRecorder);
        }

        private void Start(ref bool running, bool run, Action start)
        {
            if(running == run)
            {
                return;
            }
            running = run;
            if(run)
            {
                machine.ScheduleAction(TimeInterval.FromMilliseconds(2), _ => start());
            }
        }

        private void StartControl()
        {
            clock.Enabled = false;
            for(var queue = 0u; queue <= StreamQueue; queue++)
            {
                CreateQueue(control, queue);
            }
            registers[ControlKind] = Ready;
            registers[ControlValue] = control;
            controlFlags |= 2;
            this.Log(LogLevel.Info, "Control processor ready");
            Update();
        }

        private void StartRecorder()
        {
            for(var queue = 0u; queue < 11; queue++)
            {
                CreateQueue(recorder, queue);
            }
            registers[RecorderKind] = Ready;
            registers[RecorderValue] = recorder;
            recorderFlags |= 1;
            this.Log(LogLevel.Info, "Recording processor ready");
            Update();
        }

        private void CreateQueue(uint area, uint queue)
        {
            var descriptor = area + queue * QueueSize;
            for(var word = 0u; word < QueueSize; word += 4)
            {
                bus.WriteDoubleWord(descriptor + word, 0);
            }
            bus.WriteDoubleWord(descriptor + 0x14, area + 0x400 + queue * QueueWords * 4);
            bus.WriteDoubleWord(descriptor + 0x18, QueueWords);
        }

        // A command is an opcode, a length, and the parameters. The answer repeats the
        // opcode, then a zero status and the first parameter, which is the object handle.
        private void ControlCommand(byte[] command)
        {
            this.Log(LogLevel.Debug, "Control command {0}", BitConverter.ToString(command));
            var opcode = BitConverter.ToUInt16(command, 0);
            if((opcode & 0x8000) == 0)
            {
                return;
            }
            var answer = new byte[4 + 2 + 1 + 3 * 4];
            BitConverter.GetBytes(CommandComplete).CopyTo(answer, 0);
            BitConverter.GetBytes((ushort)(answer.Length - 4)).CopyTo(answer, 2);
            BitConverter.GetBytes(opcode).CopyTo(answer, 4);
            Array.Copy(command, 4, answer, 7, Math.Min(command.Length - 4, 4));
            switch(opcode)
            {
            case CreateRecordStream:
                BitConverter.GetBytes(control + StreamQueue * QueueSize).CopyTo(answer, 11);
                BitConverter.GetBytes(QueueWords * 4).CopyTo(answer, 15);
                break;
            case StartRecordStream:
                sequence = 0;
                clock.Enabled = true;
                break;
            case StopRecordStream:
            case ReleaseRecordStream:
                clock.Enabled = false;
                break;
            }
            Put(control + QueueSize, (uint)answer.Length << 16, answer);
            controlFlags |= 1;
            Update();
        }

        // A packet holds the packet number, the length, the direction and level of the
        // sound, and the frame. The direction is always the first of the four.
        private void DeliverFrame()
        {
            if(!recorderRunning)
            {
                return;
            }
            var packet = new byte[FrameOffset + FrameSize];
            BitConverter.GetBytes(++sequence).CopyTo(packet, 0x0c);
            BitConverter.GetBytes((ushort)(packet.Length - 0x18)).CopyTo(packet, 0x12);
            if(records.Count > 0)
            {
                var record = records.Dequeue();
                Array.Copy(record, 0, packet, LevelOffset, LevelSize);
                Array.Copy(record, LevelSize, packet, FrameOffset, FrameSize);
            }
            else
            {
                Silence.CopyTo(packet, FrameOffset);
            }
            Put(recorder + RecordingData * QueueSize, (uint)packet.Length << 16, packet);
            Put(recorder + RecordingNotice * QueueSize, 4u << 16, BitConverter.GetBytes(RecordingChannel));
            recorderFlags |= 2;
            Update();
        }

        private void Put(uint descriptor, uint header, byte[] data)
        {
            var write = bus.ReadDoubleWord(descriptor);
            var buffer = bus.ReadDoubleWord(descriptor + 0x14);
            var size = bus.ReadDoubleWord(descriptor + 0x18);
            var used = (write + size - bus.ReadDoubleWord(descriptor + 8)) % size;
            if(used + 1 + (data.Length + 3) / 4 >= size)
            {
                this.Log(LogLevel.Warning, "The application left a queue full, so an item is lost");
                return;
            }
            bus.WriteDoubleWord(buffer + write * 4, header);
            write = (write + 1) % size;
            Array.Resize(ref data, (data.Length + 3) & ~3);
            for(var at = 0; at < data.Length; at += 4)
            {
                bus.WriteDoubleWord(buffer + write * 4, BitConverter.ToUInt32(data, at));
                write = (write + 1) % size;
            }
            bus.WriteDoubleWord(descriptor, write);
        }

        private List<Tuple<uint, byte[]>> Take(uint descriptor)
        {
            var items = new List<Tuple<uint, byte[]>>();
            var write = bus.ReadDoubleWord(descriptor);
            var read = bus.ReadDoubleWord(descriptor + 8);
            var buffer = bus.ReadDoubleWord(descriptor + 0x14);
            var size = bus.ReadDoubleWord(descriptor + 0x18);
            while(read != write)
            {
                var header = bus.ReadDoubleWord(buffer + read * 4);
                var length = header >> 16;
                var data = new byte[(length + 3) & ~3u];
                read = (read + 1) % size;
                for(var at = 0; at < data.Length; at += 4)
                {
                    BitConverter.GetBytes(bus.ReadDoubleWord(buffer + read * 4)).CopyTo(data, at);
                    read = (read + 1) % size;
                }
                Array.Resize(ref data, (int)length);
                items.Add(Tuple.Create(header, data));
            }
            bus.WriteDoubleWord(descriptor + 8, read);
            return items;
        }

        private void Update()
        {
            IRQ.Set(controlFlags != 0 || recorderFlags != 0);
        }

        private ushort sequence;
        private uint controlFlags;
        private uint recorderFlags;
        private bool controlRunning;
        private bool recorderRunning;
        private bool recorderHeld = true;
        private readonly uint control;
        private readonly uint recorder;
        private readonly Dictionary<long, uint> registers = new Dictionary<long, uint>();
        private readonly Queue<byte[]> records = new Queue<byte[]>();
        private readonly LimitTimer clock;
        private readonly IBusController bus;
        private readonly IMachine machine;

        // Digital silence, encoded with
        // ffmpeg -f lavfi -i anullsrc=r=16000:cl=mono -c:a libopus -b:a 32k -vbr off -frame_duration 20 -application voip
        private static readonly byte[] Silence =
        {
            0x4b, 0x41, 0x46, 0x06, 0xe3, 0x79, 0xc8, 0xc9, 0x57, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        };

        private const ushort CommandComplete = 0x8901;
        private const ushort CreateRecordStream = 0x8580;
        private const ushort StopRecordStream = 0x8581;
        private const ushort StartRecordStream = 0x8582;
        private const ushort ReleaseRecordStream = 0x8583;
        private const uint StreamQueue = 4;
        private const uint RecordingData = 5;
        private const uint RecordingNotice = 9;
        private const uint RecordingChannel = 1;
        private const int LevelOffset = 0x1e;
        private const int LevelSize = 2;
        private const int FrameOffset = 0x24;
        private const int FrameSize = 80;
        private const uint Ready = 1;
        private const uint QueueSize = 0x34;
        private const uint QueueWords = 0x100;
        private const long ControlTrigger = 0x00;
        private const long ControlQueue = 0x10;
        private const long ControlMailbox = 0x14;
        private const long ControlMessage = 0x18;
        private const long ControlAcknowledge = 0x1c;
        private const long ControlKind = 0xa0;
        private const long ControlValue = 0xa4;
        private const long RecorderStall = 0xf4;
        private const long RecorderTrigger = 0x110;
        private const long RecorderFlags = 0x11c;
        private const long RecorderKind = 0x140;
        private const long RecorderValue = 0x144;
    }

    // The clock and reset word that holds the audio processors in reset.
    public class AudioReset : IDoubleWordPeripheral, IKnownSize
    {
        public AudioReset(AudioProcessors processors)
        {
            this.processors = processors;
            Reset();
        }

        public long Size => 4;

        public void Reset()
        {
            value = 0x11;
        }

        public uint ReadDoubleWord(long offset)
        {
            return value;
        }

        public void WriteDoubleWord(long offset, uint value)
        {
            this.value = value;
            processors.HoldInReset(value);
        }

        private uint value;
        private readonly AudioProcessors processors;
    }
}
