#nullable enable
using System.Threading;

namespace Dsa.Setup
{
    /// <summary>Where a run of setup is, from the press of Install (or Repair, Uninstall) to the
    /// engine's last answer.</summary>
    internal enum RunPhase
    {
        /// <summary>Nothing started: the first screens. Closing the window ends setup.</summary>
        Ready,

        /// <summary>Install was pressed and setup is deciding about virtualization; the engine
        /// has not been asked to do anything yet.</summary>
        Preparing,

        /// <summary>The engine is planning. It changes nothing until it applies.</summary>
        Planning,

        /// <summary>The engine is applying: caching, then running the package.</summary>
        Applying,

        /// <summary>The engine has stopped (or was never started) and setup only shows how it went.</summary>
        Done,
    }

    /// <summary>What a cancel (the Cancel button, Escape, the caption's close button, Alt+F4)
    /// does in the phase it arrives in.</summary>
    internal enum CancelStep
    {
        /// <summary>Nothing runs: the window may close.</summary>
        Close,

        /// <summary>Nothing had been asked of the engine yet; setup ended here, changing nothing.</summary>
        Ended,

        /// <summary>The engine is planning; it stops when planning ends and applies nothing.
        /// The window stays open until then.</summary>
        Stopping,

        /// <summary>The engine is applying. Setup asks whether to stop, and the engine waits
        /// for the answer (<see cref="SetupRun.Hold"/>).</summary>
        Ask,

        /// <summary>A cancel was already taken, or the question is already open: nothing more
        /// to do but wait for the engine.</summary>
        AlreadyStopping,
    }

    /// <summary>
    /// The cancel of one run of setup, shared by the window's thread, which takes the user's
    /// cancel, and the engine's thread, which reads it in each callback. A cancel at any time
    /// after Install sets it: while preparing it ends setup on the spot, while planning the
    /// engine is not told to apply, and while applying the question "Stop setup?" is asked
    /// with the engine held, so that the answer reaches the engine before it goes on.
    /// </summary>
    internal sealed class SetupRun
    {
        private readonly object gate = new object();

        /// <summary>Set while no question is open; the engine's callbacks wait on it. It is
        /// an event the answer sets, so the engine waits without polling.</summary>
        private readonly ManualResetEventSlim answered = new ManualResetEventSlim(true);

        private RunPhase phase = RunPhase.Ready;
        private volatile bool canceled;
        private bool asking;

        public RunPhase Phase
        {
            get
            {
                lock (this.gate)
                {
                    return this.phase;
                }
            }
        }

        /// <summary>Whether the user chose to stop this run.</summary>
        public bool Canceled => this.canceled;

        /// <summary>Whether the question "Stop setup?" is open and the engine is held.</summary>
        public bool Asking
        {
            get
            {
                lock (this.gate)
                {
                    return this.asking;
                }
            }
        }

        /// <summary>Install, Repair or Uninstall was pressed (or the command line started it).</summary>
        public void BeginPreparing()
        {
            lock (this.gate)
            {
                this.phase = RunPhase.Preparing;
                this.canceled = false;
                this.asking = false;
                this.answered.Set();
            }
        }

        /// <summary>The engine is about to plan. False when the run was cancelled while
        /// preparing: the engine is then never asked to plan.</summary>
        public bool BeginPlanning()
        {
            lock (this.gate)
            {
                if (this.phase != RunPhase.Preparing || this.canceled)
                {
                    return false;
                }

                this.phase = RunPhase.Planning;
                return true;
            }
        }

        /// <summary>Planning ended: true when the engine is to apply, false when a cancel
        /// came while it planned.</summary>
        public bool BeginApplying()
        {
            lock (this.gate)
            {
                if (this.phase != RunPhase.Planning || this.canceled)
                {
                    return false;
                }

                this.phase = RunPhase.Applying;
                return true;
            }
        }

        /// <summary>A cancel from the user, in whatever phase the run is.</summary>
        public CancelStep Cancel()
        {
            lock (this.gate)
            {
                switch (this.phase)
                {
                    case RunPhase.Preparing:
                        this.canceled = true;
                        this.phase = RunPhase.Done;
                        return CancelStep.Ended;
                    case RunPhase.Planning:
                        if (this.canceled)
                        {
                            return CancelStep.AlreadyStopping;
                        }

                        this.canceled = true;
                        return CancelStep.Stopping;
                    case RunPhase.Applying:
                        if (this.canceled || this.asking)
                        {
                            return CancelStep.AlreadyStopping;
                        }

                        this.asking = true;
                        this.answered.Reset();
                        return CancelStep.Ask;
                    default:
                        return CancelStep.Close;
                }
            }
        }

        /// <summary>The answer to "Stop setup?": lets the engine go on, stopping or not.</summary>
        public void Answer(bool stop)
        {
            lock (this.gate)
            {
                if (stop)
                {
                    this.canceled = true;
                }

                this.asking = false;
                this.answered.Set();
            }
        }

        /// <summary>On the engine's thread: waits while the question is open, then says whether
        /// the engine is to stop.</summary>
        public bool Hold()
        {
            this.answered.Wait();
            return this.canceled;
        }

        /// <summary>The engine has stopped: what comes now only shows how it went.</summary>
        public void Finished()
        {
            lock (this.gate)
            {
                this.phase = RunPhase.Done;
                this.asking = false;
                this.answered.Set();
            }
        }

        /// <summary>Whether the user asked to stop but the engine had already finished: the
        /// result is a success that could not be cancelled any more.</summary>
        public bool CancelTooLate(int status) => this.canceled && status >= 0;
    }
}
