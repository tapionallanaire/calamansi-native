"""Summarizes a Perfetto trace of the app recorded with `backend_device.py trace` (`analyze-trace.py` of azahar-rf).

Prints frame pacing, where the emulation thread spends its time (running, waiting for a CPU, blocked), CPU time per
thread and core cluster, the heaviest trace marker sections, the backend's counters per frame, and CPU and GPU clocks and
temperatures.

Needs the Perfetto package (pip install perfetto), which downloads the trace_processor program at its first use. --shell
takes a local one instead.
"""

import statistics

# What the C++ emulator calls the thread, and the thread of `GameActivity`, both as Android cuts them.
EMU_THREADS = ("NativeEmulation", "CalamansiNative")
FRAME_SLICE = "EmuFrame"
VBLANK_MS = 1000.0 / 59.8261  # Of the 3DS

# Thread states of Linux, as trace_processor reports them.
STATE_NAMES = {
    "Running": "running",
    "R": "runnable (waiting for a CPU)",
    "R+": "runnable (preempted)",
    "S": "sleeping (waiting on a lock, condition or I/O)",
    "D": "uninterruptible (kernel / driver wait)",
    "DK": "uninterruptible (kernel / driver wait)",
}


def ms(ns):
    return ns / 1e6


def percentile(values, pct):
    if not values:
        return 0.0
    values = sorted(values)
    k = (len(values) - 1) * pct / 100.0
    lo, hi = int(k), min(int(k) + 1, len(values) - 1)
    return values[lo] + (values[hi] - values[lo]) * (k - lo)


def format_value(name, value):
    lowered = name.lower()
    if "temp" in lowered:
        return f"{value / 1000:.1f} C" if abs(value) >= 1000 else f"{value:.1f} C"
    if "freq" in lowered or "clocks" in lowered:
        # Sources report Hz or kHz; anything this large is Hz.
        return f"{value / 1e6:.0f} MHz" if value >= 1e7 else f"{value / 1e3:.0f} MHz"
    if "bytes" in lowered:
        return f"{value / 1e6:.0f} MB/s"
    if any(per in lowered for per in ("/ second", "/second", "/ sec")):
        return f"{value / 1e6:.2f} M/s"
    return f"{value:.1f}"


class Summary:
    def __init__(self, processor, package, say=print):
        self.tp, self.package, self.say = processor, package, say
        bounds = self.rows("select start_ts, end_ts from trace_bounds")[0]
        self.trace_ns = max(bounds.end_ts - bounds.start_ts, 1)
        self.upid = None

    def rows(self, sql):
        return list(self.tp.query(sql))

    def rows_if_any(self, sql):
        """For tables that not every version of trace_processor has."""
        try:
            return self.rows(sql)
        except Exception:
            return []

    def section(self, title):
        self.say(f"\n{title}\n{'-' * len(title)}")

    def report(self):
        self.say(f"Trace of {self.trace_ns / 1e9:.1f} s")
        found = self.rows(f"""
            select upid, pid, name from process
            where name = '{self.package}' or name like '{self.package}:%'
            order by pid desc""")
        if not found:
            self.say(f"Process {self.package} not found in the trace.")
            self.clocks()
            return
        self.upid = found[0].upid
        self.say(f"Process: {found[0].name} (pid {found[0].pid})")
        self.frames()
        self.emulation_thread()
        self.threads()
        self.sections()
        self.counters()
        self.render_stages()
        self.clocks()
        self.jank()

    def frames(self):
        say = self.say
        self.section("Frame pacing")
        work = [ms(row.dur) for row in self.rows(f"""
            select s.dur from slice s join process_track pt on s.track_id = pt.id
            where pt.upid = {self.upid} and s.name = '{FRAME_SLICE}' and s.dur > 0""")]
        if work:
            over = sum(1 for w in work if w > VBLANK_MS)
            say(f"Emulated VBlank periods: {len(work)} ({len(work) / (self.trace_ns / 1e9):.1f}/s, "
                f"target {1000.0 / VBLANK_MS:.1f}/s)")
            say(f"Emulation work per VBlank (ms; excludes frame limiting and GPU throttling): "
                f"mean {statistics.mean(work):.2f}  p50 {percentile(work, 50):.2f}  "
                f"p90 {percentile(work, 90):.2f}  p99 {percentile(work, 99):.2f}  max {max(work):.2f}")
            say(f"VBlanks whose work exceeded the {VBLANK_MS:.2f} ms budget: {over} ({100.0 * over / len(work):.1f}%)")
        else:
            say(f"No '{FRAME_SLICE}' slices: app tracing was off (debug.azahar.trace=0, not a profiling build, or no "
                "game ran in the backend).")
        game = self.rows(f"""
            select min(c.value) as first, max(c.value) as last, min(c.ts) as t0, max(c.ts) as t1
            from counter c join process_counter_track t on c.track_id = t.id
            where t.upid = {self.upid} and t.name = 'azahar.game_frame'""")[0]
        if game.last is not None and game.t1 > game.t0:
            fps = (game.last - game.first) / ((game.t1 - game.t0) / 1e9)
            say(f"Guest (game) frame rate: {fps:.1f} fps")

    def emulation_thread(self):
        self.section("State of the emulation thread")
        # Earlier sessions in the same process leave threads with the same name behind: the one that ran most. (What still
        # goes on at the end of the trace has the duration -1.)
        names = ", ".join(f"'{name}'" for name in EMU_THREADS)
        threads = self.rows(f"""
            select t.utid, t.name, coalesce(sum(s.dur), 0) as run
            from thread t left join sched s on s.utid = t.utid and s.dur > 0
            where t.upid = {self.upid} and t.name in ({names})
            group by t.utid order by run desc""")
        if not threads:
            self.say("Emulation thread not found in the trace.")
            return
        utid = threads[0].utid
        self.say(f"  {threads[0].name}")
        states = self.rows(f"""
            select state, sum(dur) as dur from thread_state
            where utid = {utid} and dur > 0 group by state order by dur desc""")
        total = sum(row.dur for row in states) or 1
        for row in states:
            self.say(f"  {100.0 * row.dur / total:5.1f}%  {ms(row.dur):9.1f} ms  {STATE_NAMES.get(row.state, row.state)}")
        for row in self.rows(f"""
                select blocked_function as fn, sum(dur) as dur from thread_state
                where utid = {utid} and state in ('D', 'DK') and blocked_function is not null
                group by fn order by dur desc limit 5"""):
            self.say(f"      blocked in {row.fn}: {ms(row.dur):.1f} ms")

    def cpu_clusters(self):
        """Label of the cluster of each CPU, from linux.system_info if the trace has it."""
        cpus = self.rows_if_any("select cpu, cluster_id from cpu where cluster_id is not null")
        if cpus:
            return {row.cpu: f"cluster{row.cluster_id}" for row in cpus}
        # Else by the highest clock seen.
        return {row.cpu: f"{int(row.fmax) // 1000}MHz-max" for row in self.rows("""
            select t.cpu as cpu, max(c.value) as fmax from counter c
            join cpu_counter_track t on c.track_id = t.id
            where t.name = 'cpufreq' group by t.cpu""")}

    def threads(self):
        self.section("CPU time per thread (app process)")
        clusters = self.cpu_clusters()
        threads = {}
        for row in self.rows(f"""
                select t.utid, t.tid, t.name, s.cpu, sum(s.dur) as dur
                from sched s join thread t using (utid)
                where t.upid = {self.upid} and s.dur > 0 group by t.utid, s.cpu"""):
            _, split = threads.setdefault(row.utid, (row.name or f"tid {row.tid}", {}))
            label = clusters.get(row.cpu, f"cpu{row.cpu}")
            split[label] = split.get(label, 0) + row.dur
        self.say("  core%   = share of one core over the trace;  cluster split in parentheses")
        for name, split in sorted(threads.values(), key=lambda entry: -sum(entry[1].values()))[:15]:
            total = sum(split.values())
            parts = ", ".join(f"{label} {100.0 * part / (total or 1):.0f}%" for label, part in sorted(split.items()))
            self.say(f"  {100.0 * total / self.trace_ns:6.1f}%  {name:<20} ({parts})")

    def sections(self):
        self.section("Heaviest trace marker sections (all app threads)")
        data = self.rows(f"""
            select t.name as thread, s.name as name, count(*) as cnt, sum(s.dur) as total, max(s.dur) as longest
            from slice s join thread_track tt on s.track_id = tt.id join thread t using (utid)
            where t.upid = {self.upid} and s.dur > 0
            group by t.name, s.name order by total desc limit 30""")
        if not data:
            self.say("No trace marker sections found.")
            return
        self.say(f"  {'total ms':>9} {'count':>7} {'max ms':>8}  thread / section")
        for row in data:
            self.say(f"  {ms(row.total):9.1f} {row.cnt:7d} {ms(row.longest):8.2f}  {row.thread} / {row.name}")

    def counters(self):
        self.section("Counters of the backend (per emulated VBlank)")
        data = self.rows(f"""
            select t.name as name, avg(c.value) as mean, max(c.value) as peak, sum(c.value) as total
            from counter c join process_counter_track t on c.track_id = t.id
            where t.upid = {self.upid} and t.name like 'azahar.%' and t.name != 'azahar.game_frame'
            group by t.name order by t.name""")
        if not data:
            self.say("No counters found.")
            return
        self.say(f"  {'mean':>9} {'max':>8} {'total':>9}  counter")
        for row in data:
            self.say(f"  {row.mean:9.1f} {row.peak:8.0f} {row.total:9.0f}  {row.name}")

    def time_weighted(self, track_table, track_filter="1"):
        """Mean over time, lowest and highest value of every counter track of a table."""
        return self.rows(f"""
            with c as (
                select t.id as track_id, t.name as name, c.ts as ts, c.value as value,
                       lead(c.ts) over (partition by c.track_id order by c.ts) as next_ts
                from counter c join {track_table} t on c.track_id = t.id
                where {track_filter})
            select track_id, name,
                   sum(value * (coalesce(next_ts, (select end_ts from trace_bounds)) - ts)) /
                   max(sum(coalesce(next_ts, (select end_ts from trace_bounds)) - ts), 1) as mean,
                   min(value) as low, max(value) as peak
            from c group by track_id order by name""")

    def say_counter_rows(self, data):
        """Sampled rates jump in single samples, so p95 is of more use as an upper bound than the highest."""
        valid = [row for row in data if row.peak is not None and abs(row.peak) < 1e18]
        values = {}
        if valid:
            ids = ",".join(str(row.track_id) for row in valid)
            for row in self.rows(f"select track_id, value from counter where track_id in ({ids})"):
                values.setdefault(row.track_id, []).append(row.value)
        for row in valid:
            p95 = percentile(values.get(row.track_id, []), 95)
            mean, p95, peak = (format_value(row.name, value) for value in (row.mean, p95, row.peak))
            self.say(f"  {row.name:<44} mean {mean:>11}   p95 {p95:>11}   max {peak:>11}")

    def clocks(self):
        self.section("CPU clocks (time-weighted)")
        cpu_of = {row.id: row.cpu for row in self.rows("select id, cpu from cpu_counter_track where name = 'cpufreq'")}
        for row in self.time_weighted("cpu_counter_track", "t.name = 'cpufreq'"):
            self.say(f"  cpu{cpu_of.get(row.track_id, '?')}: mean {row.mean / 1000:5.0f} MHz   "
                     f"min {row.low / 1000:5.0f} MHz   max {row.peak / 1000:5.0f} MHz")
        self.section("GPU counters and clock (mean is time-weighted)")
        data = self.time_weighted("gpu_counter_track")
        self.say_counter_rows(data)
        if not data:
            self.say("  none recorded (trace --gpu records hardware counters)")
        self.section("Device clocks and temperatures (mean is time-weighted)")
        # GPU devfreq, the clock of the L3 cache and thermal zones. Other devfreq nodes are votes for a bus, in units
        # of the driver.
        data = self.time_weighted("counter_track", """
            t.id not in (select id from gpu_counter_track)
            and t.id not in (select id from cpu_counter_track)
            and t.id not in (select id from process_counter_track)
            and (t.name like '%kgsl%' or t.name like '%gpu%' or t.name like '%-l3-%' or t.name like '%temp%')
            and t.name not like '%gpubw%' and t.name not like '%busmon%'""")
        self.say_counter_rows(data)
        if not data:
            self.say("  none recorded")

    def render_stages(self):
        self.section("GPU render stages (driver timeline, per emulated VBlank)")
        data = self.rows_if_any(f"""
            select name, count(*) as cnt, sum(dur) as total, max(dur) as longest
            from gpu_slice where upid = {self.upid} or upid is null
            group by name order by total desc limit 12""")
        if not data:
            self.say("  none recorded (trace --gpu, with the app started after that enabled them)")
            return
        vblanks = self.rows(f"select count(*) as n from slice where name = '{FRAME_SLICE}'")[0].n or 1
        self.say(f"  {'ms/VBlank':>9} {'count/VBlank':>12} {'max ms':>7}  stage   (stages can overlap)")
        for row in data:
            self.say(f"  {ms(row.total) / vblanks:9.2f} {row.cnt / vblanks:12.1f} {ms(row.longest):7.2f}  {row.name}")
        passes = self.rows_if_any(f"""
            select render_target, count(*) as cnt from gpu_slice
            where (upid = {self.upid} or upid is null) and render_target is not null and depth = 0
            group by render_target order by cnt desc limit 1""")
        if passes:
            self.say(f"  Busiest render target: {passes[0].cnt / vblanks:.1f} stages per VBlank "
                     "(many stages per target means render passes are split up)")

    def jank(self):
        self.section("SurfaceFlinger frame timeline (app layer)")
        data = self.rows_if_any(f"""
            select jank_type, count(*) as cnt from actual_frame_timeline_slice
            where upid = {self.upid} group by jank_type order by cnt desc""")
        for row in data:
            self.say(f"  {row.cnt:6d}  {row.jank_type}")
        if not data:
            self.say("  no frame timeline data")


def summarize(trace, package, shell=None, say=print):
    """Whether there was the package to do it."""
    try:
        from perfetto.trace_processor import TraceProcessor, TraceProcessorConfig
    except ImportError:
        say("For a text summary: pip install perfetto, then backend_device.py summary <trace>")
        return False
    config = TraceProcessorConfig(bin_path=shell) if shell else TraceProcessorConfig()
    processor = TraceProcessor(trace=str(trace), config=config)
    try:
        say(f"Trace: {trace}")
        Summary(processor, package, say).report()
    finally:
        processor.close()
    return True
