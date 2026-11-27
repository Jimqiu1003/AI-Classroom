"""Measure one authorized classroom recording on this computer."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import time
import uuid


def word_error_rate(reference, hypothesis):
    expected = re.findall(r"[^\W_]+(?:'[^\W_]+)*", reference.casefold())
    actual = re.findall(r"[^\W_]+(?:'[^\W_]+)*", hypothesis.casefold())
    if not expected:
        raise ValueError("Reference transcript must contain words")
    previous = list(range(len(actual) + 1))
    for index, word in enumerate(expected, 1):
        current = [index]
        for column, candidate in enumerate(actual, 1):
            current.append(min(current[-1] + 1, previous[column] + 1,
                               previous[column - 1] + (word != candidate)))
        previous = current
    return previous[-1] / len(expected)


def sample_resources(pid, stop, measurements):
    process = None
    try:
        import psutil
    except ImportError:
        pass
    else:
        try:
            process = psutil.Process(pid)
        except psutil.Error:
            pass
    while not stop.is_set():
        if process is not None:
            try:
                tree = [process, *process.children(recursive=True)]
                rss = 0
                for member in tree:
                    try:
                        rss += member.memory_info().rss
                    except psutil.Error:
                        continue
                measurements["worker_tree_sampled_peak_rss_bytes"] = max(
                    rss, measurements.get("worker_tree_sampled_peak_rss_bytes", 0)
                )
            except psutil.Error:
                process = None
        try:
            result = subprocess.check_output(
                ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
                text=True, timeout=2,
            )
            values = [int(line.strip()) for line in result.splitlines() if line.strip().isdigit()]
            peaks = measurements.get("gpu_system_peak_per_device_mib", [])
            if values and (not peaks or len(peaks) == len(values)):
                measurements["gpu_system_peak_per_device_mib"] = [
                    max(a, b) for a, b in zip(peaks or values, values)
                ]
        except (OSError, subprocess.SubprocessError):
            pass
        stop.wait(0.5)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recording",type=Path)
    parser.add_argument("data",type=Path)
    parser.add_argument("--engine",choices=["qwen","whisper"],default="qwen")
    parser.add_argument("--duration",required=True,type=float,help="Recording length in seconds")
    parser.add_argument("--output", required=True, type=Path,
                        help="Independent directory for benchmark outputs")
    parser.add_argument("--worker", type=Path, help="Use worker from a fixed baseline revision")
    parser.add_argument("--python", type=Path, help="Use an existing interpreter without copying packages")
    parser.add_argument("--reference", type=Path, help="UTF-8 reference text for word error rate")
    parser.add_argument("--sample-resources", action="store_true", help="Sample worker RSS and system VRAM")
    parser.add_argument("--checkpoint-run", type=uuid.UUID, help="Run ID for the current Qwen worker's persistent checkpoint")
    args=parser.parse_args()
    if args.duration<=0:
        parser.error("--duration must be positive")
    worker=args.worker or Path(__file__).resolve().parents[2]/"workers/ai/worker.py"
    python=args.python or args.data/"models/worker-env/Scripts/python.exe"
    directory=args.output/("benchmark-"+str(time.time_ns()))
    directory.mkdir(parents=True)
    request={"asset":{"path":str(args.recording.resolve())},"stage":"asr","root":str(args.data.resolve())}
    with args.recording.open("rb") as source:
        digest=hashlib.file_digest(source,"sha256").hexdigest()
    if args.checkpoint_run:
        request["run_id"] = str(args.checkpoint_run)
        request["asset"]["id"] = str(uuid.uuid5(uuid.NAMESPACE_OID, digest))
    start=time.monotonic()
    process=subprocess.Popen([str(python) if python.is_file() else sys.executable,"-X","utf8",str(worker)],
        stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,encoding="utf-8",
        env={**os.environ,"CLASSROOM_ASR":args.engine,"HF_HUB_OFFLINE":"1",
             "TRANSFORMERS_OFFLINE":"1","PYTHONDONTWRITEBYTECODE":"1"})
    measurements = {}
    stop = threading.Event()
    sampler = threading.Thread(target=sample_resources, args=(process.pid, stop, measurements))
    if args.sample_resources:
        sampler.start()
    try:
        stdout, stderr = process.communicate(json.dumps(request))
    finally:
        seconds=time.monotonic()-start
        if args.sample_resources:
            stop.set()
            sampler.join()
    with worker.open("rb") as source:
        worker_hash=hashlib.file_digest(source,"sha256").hexdigest()
    report={"engine":args.engine,"worker_sha256":worker_hash,"audio_sha256":digest,"audio_seconds":args.duration,"runtime_seconds":seconds,
            "rtf":seconds/args.duration,"exit_code":process.returncode, "resources":measurements}
    if args.checkpoint_run:
        report["checkpoint_run"] = str(args.checkpoint_run)
    if process.returncode:
        report["error"]=stderr[-1600:]
    else:
        rows=json.loads(stdout)
        (directory/"transcript.json").write_text(json.dumps(rows,ensure_ascii=False),encoding="utf-8")
        report.update(segments=len(rows),last_segment_end=rows[-1]["end"] if rows else None)
        if args.reference:
            report["wer"]=word_error_rate(args.reference.read_text(encoding="utf-8-sig"),
                                          " ".join(row["text"] for row in rows))
    (directory/"report.json").write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding="utf-8")
    print(directory)
    raise SystemExit(process.returncode)


if __name__=="__main__":
    main()
