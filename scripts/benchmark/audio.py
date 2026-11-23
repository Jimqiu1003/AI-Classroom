"""Measure one authorized classroom recording on this computer."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recording",type=Path)
    parser.add_argument("data",type=Path)
    parser.add_argument("--engine",choices=["qwen","whisper"],default="qwen")
    parser.add_argument("--duration",required=True,type=float,help="Recording length in seconds")
    args=parser.parse_args()
    if args.duration<=0:
        parser.error("--duration must be positive")
    worker=Path(__file__).resolve().parents[2]/"workers/ai/worker.py"
    python=args.data/"models/worker-env/Scripts/python.exe"
    directory=args.data/"logs"/("benchmark-"+str(time.time_ns()))
    directory.mkdir(parents=True)
    request={"asset":{"path":str(args.recording.resolve())},"stage":"asr","root":str(args.data.resolve())}
    with args.recording.open("rb") as source:
        digest=hashlib.file_digest(source,"sha256").hexdigest()
    start=time.monotonic()
    result=subprocess.run([str(python) if python.is_file() else sys.executable,"-X","utf8",str(worker)],
        input=json.dumps(request),capture_output=True,text=True,encoding="utf-8",
        env={**os.environ,"CLASSROOM_ASR":args.engine,"HF_HUB_OFFLINE":"1"})
    seconds=time.monotonic()-start
    report={"engine":args.engine,"audio_sha256":digest,"audio_seconds":args.duration,"runtime_seconds":seconds,
            "rtf":seconds/args.duration,"exit_code":result.returncode}
    if result.returncode:
        report["error"]=result.stderr[-1600:]
    else:
        rows=json.loads(result.stdout)
        (directory/"transcript.json").write_text(json.dumps(rows,ensure_ascii=False),encoding="utf-8")
        report.update(segments=len(rows),last_segment_end=rows[-1]["end"] if rows else None)
    (directory/"report.json").write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding="utf-8")
    print(directory)
    raise SystemExit(result.returncode)


if __name__=="__main__":
    main()
