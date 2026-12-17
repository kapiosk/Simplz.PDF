"""Load benchmark for Simplz.PDF.

Runs each scenario at several concurrency levels for a fixed time against
TARGET_URL and records throughput, latency percentiles and errors. With the
Docker socket mounted it also measures the target container: cold start
(restart -> /health, -> first PDF), idle and peak memory, CPU, image size.

Writes a JSON report to RESULTS_DIR/<label>.json and prints a table.
"""

import asyncio
import json
import os
import statistics
import sys
import time
from dataclasses import dataclass, field

import httpx

TARGET = os.environ.get("TARGET_URL", "http://target:5501").rstrip("/")
FIX = os.environ.get("FIXTURES_HTTP", "http://fixtures:8080").rstrip("/")
LABEL = os.environ.get("BENCH_LABEL", "target")
CONTAINER = os.environ.get("TARGET_CONTAINER", "")
IMAGE = os.environ.get("TARGET_IMAGE", "")
DURATION = float(os.environ.get("BENCH_SECONDS", "10"))
RESULTS_DIR = os.environ.get("RESULTS_DIR", "/results")
DOCKER_SOCK = "/var/run/docker.sock"

SMALL_HTML = "<html><body><h1>Invoice 42</h1><p>Hello from the benchmark.</p></body></html>"
LARGE_HTML = (
    "<html><head><style>td{border:1px solid #999;padding:2px}</style></head><body><table>"
    + "".join(f"<tr><td>{i}</td><td>Line item {i}</td><td>{i * 3.14:.2f}</td></tr>" for i in range(2000))
    + "</table></body></html>"
)


def scenarios():
    return [
        # name, method, path, kwargs, concurrency levels
        ("health", "GET", "/health", {}, [1, 32]),
        ("Test", "GET", "/Test", {}, [1, 8]),
        ("PDF small", "POST", "/PDF", {"content": SMALL_HTML.encode()}, [1, 4, 16]),
        ("PDF large", "POST", "/PDF", {"content": LARGE_HTML.encode()}, [1, 4]),
        ("PDFURL invoice", "GET", "/PDFURL", {"params": {"dataUrl": f"{FIX}/invoice.html"}}, [1, 4, 16]),
        ("PDFToImage tall", "GET", "/PDFToImage", {"params": {"dataUrl": f"{FIX}/tall.html"}}, [1, 4]),
    ]


# --- docker stats via the engine API ---------------------------------------


class Docker:
    def __init__(self):
        self.ok = bool(CONTAINER) and os.path.exists(DOCKER_SOCK)
        self.client = (
            httpx.AsyncClient(transport=httpx.AsyncHTTPTransport(uds=DOCKER_SOCK), base_url="http://docker", timeout=60)
            if self.ok
            else None
        )

    async def stats(self):
        r = await self.client.get(f"/containers/{CONTAINER}/stats", params={"stream": "false", "one-shot": "true"})
        s = r.json()
        mem = s["memory_stats"]
        # Same figure `docker stats` shows: usage minus page cache.
        cache = mem.get("stats", {}).get("inactive_file", 0)
        return {"mem": mem.get("usage", 0) - cache, "cpu_ns": s["cpu_stats"]["cpu_usage"]["total_usage"]}

    async def restart(self):
        r = await self.client.post(f"/containers/{CONTAINER}/restart", params={"t": "10"})
        r.raise_for_status()

    async def image_size(self):
        if not IMAGE:
            return None
        r = await self.client.get(f"/images/{IMAGE}/json")
        return r.json().get("Size") if r.status_code == 200 else None


class Sampler:
    """Samples container memory/CPU in the background while a scenario runs."""

    def __init__(self, docker):
        self.docker = docker
        self.samples = []
        self._task = None

    async def _run(self):
        while True:
            try:
                self.samples.append(await self.docker.stats())
            except Exception:
                pass
            await asyncio.sleep(0.25)

    def __enter__(self):
        if self.docker.ok:
            self._task = asyncio.get_running_loop().create_task(self._run())
        return self

    def __exit__(self, *exc):
        if self._task:
            self._task.cancel()

    def summary(self, seconds):
        if len(self.samples) < 2:
            return {}
        cpu = (self.samples[-1]["cpu_ns"] - self.samples[0]["cpu_ns"]) / 1e9
        return {"peak_mem_mb": max(s["mem"] for s in self.samples) / 2**20, "cpu_cores_avg": cpu / seconds}


# --- load generation ---------------------------------------------------------


@dataclass
class Result:
    name: str
    concurrency: int
    latencies: list = field(default_factory=list)
    errors: int = 0
    bytes: int = 0
    seconds: float = 0.0
    resources: dict = field(default_factory=dict)

    def row(self):
        lat = sorted(self.latencies)
        def pct(p):
            return lat[min(len(lat) - 1, int(p / 100 * len(lat)))] * 1000 if lat else float("nan")
        return {
            "scenario": self.name,
            "concurrency": self.concurrency,
            "requests": len(lat),
            "errors": self.errors,
            "rps": len(lat) / self.seconds if self.seconds else 0,
            "p50_ms": pct(50),
            "p95_ms": pct(95),
            "p99_ms": pct(99),
            "mean_ms": statistics.fmean(lat) * 1000 if lat else float("nan"),
            "avg_bytes": self.bytes / len(lat) if lat else 0,
            **self.resources,
        }


async def run_scenario(client, docker, name, method, path, kwargs, concurrency):
    res = Result(name, concurrency)
    for _ in range(min(concurrency, 4)):  # warm-up
        await client.request(method, path, **kwargs)

    deadline = time.monotonic() + DURATION

    async def worker():
        while time.monotonic() < deadline:
            t0 = time.perf_counter()
            try:
                r = await client.request(method, path, **kwargs)
                dt = time.perf_counter() - t0
                if r.status_code == 200:
                    res.latencies.append(dt)
                    res.bytes += len(r.content)
                else:
                    res.errors += 1
            except httpx.HTTPError:
                res.errors += 1

    start = time.monotonic()
    with Sampler(docker) as sampler:
        await asyncio.gather(*(worker() for _ in range(concurrency)))
    res.seconds = time.monotonic() - start
    res.resources = sampler.summary(res.seconds)
    return res


async def wait_for(client, path, timeout=120):
    t0 = time.perf_counter()
    while time.perf_counter() - t0 < timeout:
        try:
            r = await client.get(path)
            if r.status_code == 200:
                return time.perf_counter() - t0
        except httpx.HTTPError:
            pass
        await asyncio.sleep(0.02)
    raise RuntimeError(f"{path} not ready after {timeout}s")


async def cold_start(client, docker, runs=3):
    """Restart the container; time until /health answers and until the first
    PDF is produced (which includes launching Chromium)."""
    out = []
    for _ in range(runs):
        await docker.restart()
        t0 = time.perf_counter()
        health = await wait_for(client, "/health")
        await client.get("/Test")
        first_pdf = time.perf_counter() - t0
        out.append({"health_s": health, "first_pdf_s": first_pdf})
    await asyncio.sleep(2)
    idle = await docker.stats()
    return {
        "health_s": statistics.median(o["health_s"] for o in out),
        "first_pdf_s": statistics.median(o["first_pdf_s"] for o in out),
        "idle_mem_after_first_pdf_mb": idle["mem"] / 2**20,
    }


async def main():
    docker = Docker()
    limits = httpx.Limits(max_connections=64, max_keepalive_connections=64)
    async with httpx.AsyncClient(base_url=TARGET, timeout=120, limits=limits) as client:
        await wait_for(client, "/health")
        report = {"label": LABEL, "duration_s": DURATION, "container": {}, "results": []}

        if docker.ok:
            report["container"]["image_size_mb"] = (await docker.image_size() or 0) / 2**20
            print("measuring cold start...", flush=True)
            report["container"].update(await cold_start(client, docker))

        only = set(filter(None, os.environ.get("BENCH_ONLY", "").split(",")))
        for name, method, path, kwargs, levels in scenarios():
            if only and name not in only:
                continue
            for c in levels:
                print(f"{name} c={c} ...", end=" ", flush=True)
                r = (await run_scenario(client, docker, name, method, path, kwargs, c)).row()
                report["results"].append(r)
                print(f"{r['rps']:.1f} req/s p50={r['p50_ms']:.1f}ms p95={r['p95_ms']:.1f}ms err={r['errors']}", flush=True)

        if docker.ok:
            final = await docker.stats()
            report["container"]["mem_after_load_mb"] = final["mem"] / 2**20

    os.makedirs(RESULTS_DIR, exist_ok=True)
    path = os.path.join(RESULTS_DIR, f"{LABEL}.json")
    with open(path, "w") as f:
        json.dump(report, f, indent=2)
    print(f"\nwrote {path}")
    print(json.dumps(report["container"], indent=2))


if __name__ == "__main__":
    asyncio.run(main())
    sys.exit(0)
