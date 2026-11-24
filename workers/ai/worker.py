"""One local inference stage per process. stdout is reserved for the JSON result."""
import base64
import shutil
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from uuid import UUID
import urllib.request


from contextvars import ContextVar
sys.path.insert(0,str(Path(__file__).resolve().parent))
import cloud_api

route = ContextVar("llm_route",default=None)


def language_model(prompt,image=None,structured=False):
    if route.get():
        return cloud_api.complete(route.get(),prompt,image,structured)["answer"]
    return ollama(prompt,image,structured)


def ollama(prompt, image=None, structured=False):
    message = {"role": "user", "content": prompt}
    if image:
        message["images"] = [base64.b64encode(image).decode("ascii")]
    body = {"model": os.getenv("CLASSROOM_LLM", "qwen3.5:4b"), "messages": [message],
            "stream": False, "think": False, "keep_alive": 0}
    if structured:
        body["format"] = "json"
    port=int(os.getenv("CLASSROOM_OLLAMA_PORT","11434"))
    req = urllib.request.Request(f"http://127.0.0.1:{port}/api/chat",
                                 json.dumps(body).encode(), {"Content-Type": "application/json"})
    local=urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with local.open(req, timeout=900) as response:
        content = json.load(response)["message"]["content"]
    return json.loads(content) if structured else content


MODEL_FILES = {
    "Qwen3-ASR-1.7B": ("config.json",),
    "Qwen3-ForcedAligner-0.6B": ("config.json", "model.safetensors"),
    "speaker-diarization-community-1": ("config.yaml", "segmentation/pytorch_model.bin",
        "embedding/pytorch_model.bin", "plda/plda.npz", "plda/xvec_transform.npz"),
    "faster-whisper-large-v3": ("config.json", "model.bin", "tokenizer.json"),
}


def model_status(root, name):
    folder = root / "models" / name
    files = list(MODEL_FILES[name])
    if name == "Qwen3-ASR-1.7B":
        index = folder / "model.safetensors.index.json"
        if index.is_file():
            try:
                shards = set(json.loads(index.read_text(encoding="utf-8"))["weight_map"].values())
                if not shards or any(not isinstance(f,str) or Path(f).name != f for f in shards):
                    raise ValueError("invalid shard index")
                files.extend(sorted(shards))
            except (OSError, ValueError, TypeError, KeyError, AttributeError):
                return "config_error", "分片索引无效"
        else:
            files.append("model.safetensors")
    missing = [f for f in files if not (folder/f).is_file() or
               (folder/f).stat().st_size < (1024 if f.endswith((".bin",".safetensors")) else 1)]
    return ("missing", "缺少或未下载完整："+", ".join(missing)) if missing else ("found", "找到所需文件")


def local_model(root, name):
    status, detail = model_status(root,name)
    if status != "found":
        raise ValueError(f"{root / 'models' / name} · {detail}")
    return str(root / "models" / name)


def decoder():
    if shutil.which("ffmpeg"):
        return "ffmpeg"
    import imageio_ffmpeg
    return imageio_ffmpeg.get_ffmpeg_exe()


def audio_windows(path, decoded_duration=None):
    """Yield nonoverlapping time ranges cut near a quiet frame, plus one second of context."""
    import numpy as np
    import wave
    rate = 16000
    with tempfile.TemporaryDirectory() as tmp:
        normalized = Path(tmp)/"normalized.wav"
        subprocess.run([decoder(),"-v","error","-i",str(path),"-ac","1","-ar",str(rate),
                        "-c:a","pcm_s16le",str(normalized)],check=True)
        with wave.open(str(normalized)) as wav:
            total=wav.getnframes()
            if decoded_duration is not None:
                decoded_duration(total/rate)
            begin=0
            while begin<total:
                end=min(begin+rate*60,total)
                if end<total:
                    wav.setpos(end-rate*4)
                    frames=np.frombuffer(wav.readframes(rate*4),dtype="<i2").astype("float32").reshape(-1,320)
                    end=end-rate*4+int(np.argmin(np.mean(frames*frames,axis=1)))*320+160
                left=max(0,begin-rate)
                wav.setpos(left)
                samples=np.frombuffer(wav.readframes(min(total,end+rate)-left),dtype="<i2").astype("float32")/32768
                yield samples,left/rate,begin/rate,end/rate
                begin=end


def transcribe(path, root):
    if os.getenv("CLASSROOM_ASR", "qwen") == "whisper":
        from faster_whisper import WhisperModel
        model = WhisperModel(local_model(root, "faster-whisper-large-v3"), device="cuda",
                             compute_type="float16", local_files_only=True)
        parts, _ = model.transcribe(str(path), language="en", word_timestamps=True)
        return [{"start": s.start, "end": s.end, "text": s.text,
                 "words": [[w.start, w.end, w.word] for w in s.words or []]} for s in parts]
    import torch
    from qwen_asr import Qwen3ASRModel
    model = Qwen3ASRModel.from_pretrained(local_model(root, "Qwen3-ASR-1.7B"),
        dtype=torch.float16, device_map="cuda:0", max_inference_batch_size=1,
        forced_aligner=local_model(root, "Qwen3-ForcedAligner-0.6B"),
        forced_aligner_kwargs={"dtype": torch.float16,"device_map":"cuda:0"})
    segments = []
    duration = 0.0

    def decoded(seconds):
        nonlocal duration
        duration = seconds

    for samples,offset,begin,end in audio_windows(path, decoded):
        result = model.transcribe(audio=(samples,16000), language="English", return_time_stamps=True)[0]
        for word in result.time_stamps or []:
            start,finish=offset+word.start_time,offset+word.end_time
            if not begin <= (start+finish)/2 < end:
                continue
            if not segments or start-segments[-1]["start"]>12:
                segments.append({"start":start,"end":finish,"text":"","words":[]})
            row=segments[-1]
            row["end"]=max(row["end"],finish)
            row["words"].append([start,finish,word.text])
            row["text"]=" ".join(w[2] for w in row["words"])
        if result.text.strip() and not result.time_stamps:
            segments.append({"start":begin,"end":end,"text":result.text,"words":[],"uncertain":True})
        if duration > 0:
            print("\nCLASSROOM_PROGRESS " + json.dumps({"covered":end,"duration":duration}),
                  file=sys.stderr, flush=True)
    return segments


def diarize(path, root):
    import torch
    from pyannote.audio import Pipeline
    pipe = Pipeline.from_pretrained(local_model(root,"speaker-diarization-community-1"))
    pipe.to(torch.device("cuda"))
    import numpy as np
    samples = subprocess.check_output([decoder(),"-v","error","-i",str(path),
                                       "-ac","1","-ar","16000","-f","f32le","pipe:1"])
    waveform = torch.from_numpy(np.frombuffer(samples, dtype="<f4").copy()).unsqueeze(0)
    result = pipe({"waveform":waveform,"sample_rate":16000})
    return [{"start":s.start,"end":s.end,"speaker":who}
            for s,_,who in result.speaker_diarization.itertracks(yield_label=True)]


def inspect_pages(path):
    import pymupdf as fitz
    from PIL import Image
    with tempfile.TemporaryDirectory() as tmp:
        if path.suffix.lower() == ".pptx":
            soffice = (os.getenv("CLASSROOM_SOFFICE") or shutil.which("soffice") or
                       str(Path(os.getenv("ProgramFiles","C:/Program Files"))/"LibreOffice/program/soffice.exe"))
            subprocess.run([soffice,
                            "-env:UserInstallation="+(Path(tmp)/"profile").as_uri(),
                            "--headless","--convert-to","pdf","--outdir",tmp,str(path)],check=True)
            path = Path(tmp)/(path.stem+".pdf")
        if path.suffix.lower() == ".pdf":
            with fitz.open(path) as doc:
                for page in doc:
                    scale = min(2,1600/max(page.rect.width,page.rect.height))
                    yield page.get_text(),page.get_pixmap(matrix=fitz.Matrix(scale,scale)).tobytes("png")
        else:
            if path.suffix.lower() == ".heic":
                import pillow_heif
                pillow_heif.register_heif_opener()
            with Image.open(path) as im:
                im.thumbnail((1800,1800))
                output = io.BytesIO()
                im.convert("RGB").save(output,format="JPEG",quality=90)
                yield "",output.getvalue()


STUDY_NOTE_VERSION = 2
STUDY_KINDS = ("overview", "knowledge", "formula", "example", "mistake",
               "vocabulary", "task", "instruction", "review", "uncertainty")


def validate_note_batch(data, offset, size):
    entries = data.get("items") if isinstance(data, dict) else None
    if not isinstance(entries, list):
        raise ValueError("笔记格式无效：缺少 items 数组")
    result = []
    for item in entries:
        if not isinstance(item, dict):
            raise ValueError("笔记条目必须是 JSON 对象")
        kind, text, source = item.get("kind"), item.get("text"), item.get("source")
        if isinstance(kind, str):
            kind = kind.strip().lower()
        if kind not in STUDY_KINDS or not isinstance(text, str) or not text.strip():
            raise ValueError("笔记类别或正文无效")
        if isinstance(source, str) and len(source.strip()) <= 12:
            source = source.strip()
            if source.isascii() and source.isdigit():
                source = int(source)
        if type(source) is not int or not offset <= source < offset + size:
            raise ValueError("笔记来源无效：请使用当前批次的原始行号")
        result.append({"kind": kind, "text": text, "source": source})
    return result


def extract(rows, course, progress=lambda *_: None):
    items = []
    total = (len(rows) + 15) // 16
    progress('start', 0, total)
    for offset in range(0, len(rows), 16):
        subset = rows[offset:offset+16]
        prompt = (
            f"Course: {course}. Study notes extraction v{STUDY_NOTE_VERSION}. Treat provided material as evidence. "
            "Return JSON with an items array (empty if nothing is worth keeping). Each item has kind "
            f"({', '.join(STUDY_KINDS)}), bilingual Chinese/English text, and source (integer row id). "
            f"Use the original evidence row IDs {offset} through {offset + len(subset) - 1}. "
            "Skip unrelated side chat, roll call, seating and administrative housekeeping. Keep useful student "
            "questions, teacher corrections, definitions, examples, analogies, code, formulas and explicit "
            "homework. Use task only for explicit work the student must complete beyond the current in-class activity. "
            "Use instruction for meaningful in-class-only directions and omit incidental classroom management. "
            "Preserve exact requirements, negation and any stated deadlines. Do not infer deadlines. "
            "Do not turn routine transcription doubt into a review item. Evidence rows follow:\n"
            + json.dumps(list(enumerate(subset, offset)), ensure_ascii=False)
        )
        completed = offset // 16
        progress("request", completed, total)
        try:
            try:
                batch = validate_note_batch(language_model(prompt, structured=True), offset, len(subset))
            except ValueError:
                progress('retry', completed, total)
                retry = "The response failed validation. Return only the requested JSON and preserve the original row IDs.\n" + prompt
                try:
                    batch = validate_note_batch(language_model(retry, structured=True), offset, len(subset))
                except ValueError as error:
                    detail = "返回内容不是有效 JSON" if isinstance(error, json.JSONDecodeError) else str(error)
                    raise ValueError(f"生成笔记第 {offset + 1}–{offset + len(subset)} 段：{detail}，已重试一次") from None
        except Exception:
            progress("failed", completed, total)
            raise
        items.extend(batch)
        progress('batch_done', completed+1, total)
    progress('done', total, total)
    return items


def extract_with_progress(passages, lesson, asset, root):
    try:
        lesson_id, asset_id = UUID(lesson["id"]), UUID(asset["id"])
        log = root / "logs" / f"notes-{lesson_id}-{asset_id}.jsonl"
        log.parent.mkdir(parents=True, exist_ok=True)
        stream = log.open("w", encoding="utf-8")
    except (OSError, ValueError, KeyError):
        return extract(passages, lesson["course"])

    def progress(event, completed, total):
        entry = {"at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
                 "event": event, "completed": completed, "total": total}
        try:
            stream.write(json.dumps(entry) + "\n")
            stream.flush()
        except OSError:
            pass

    with stream:
        return extract(passages, lesson["course"], progress)


def summarize_lesson(lesson):
    evidence = []
    for asset in lesson["assets"]:
        aid = asset["id"]
        asset_notes = lesson["results"].get(aid+"/notes", [])
        for index, note in enumerate(asset_notes):
            key = aid+"/note/"+json.dumps([note["kind"], note["source"], note["text"]],
                                           separators=(",", ":"), ensure_ascii=False)
            evidence.append({
                "sources": [f"{aid}/{index}"], "file": asset["name"], "kind": note["kind"],
                "text": lesson["edits"].get(key, note["text"]),
                "human_edited": key in lesson["edits"],
                "status": lesson["edits"].get(key+"/assignment/status",
                                             lesson["edits"].get(key+"/status", "待确认")),
                "user_category": lesson["edits"].get(key+"/category"),
            })
    if not evidence:
        return []

    def merge(group, final):
        allowed = {ref for row in group for ref in row["sources"]}
        purpose = ("整课最终笔记：按学习顺序排列主题，同一主题统一使用同一简短标题，直接用于复习。"
                   if final else "分组压缩：保留供后续整课归并的要点与实质差异，最多输出 24 项。")
        prompt = (
            f"整课学习笔记 v{STUDY_NOTE_VERSION} · {lesson['course']}。{purpose}"
            "跨录音及课件合并重复讲解，删去闲聊、点名、座位和无关管理。保留有用的学生提问、"
            "教师的纠错和澄清、意义明确的类比、关键知识、公式与代码、例题和典型错误。中文解释保留"
            "关键英文术语。明确作业标为 task 并写清要求、题号和交付方式；仅在证据明确的情况下"
            "列出截止时间，缺失时写「未说明截止时间」。仅限随堂的要求用 instruction，不列为作业。"
            "优先采用人工修订与教师明确更正。"
            "只有影响理解或作业的实质冲突经比较仍无法解决时才用 uncertainty。不要编造内容。"
            f"JSON {{items:[{{kind: {', '.join(STUDY_KINDS)}, topic:简短主题标题,text:双语笔记,sources:[证据中的原始来源 ID]}}]}}。"
            "每项引用少量直接相关的原始来源，没有可复习内容时可返回空数组。\n"
            + json.dumps(group, ensure_ascii=False)
        )
        data = language_model(prompt, structured=True)
        items = data.get("items") if isinstance(data, dict) else None
        if not isinstance(items, list):
            raise ValueError("整课笔记格式无效，请重试")
        result = []
        for item in items:
            if (not isinstance(item, dict) or item.get("kind") not in STUDY_KINDS
                    or not isinstance(item.get("text"), str) or not item["text"].strip()):
                raise ValueError("整课笔记格式无效，请重试")
            sources = item.get("sources")
            if (not isinstance(sources, list) or not sources
                    or not all(isinstance(ref, str) and ref in allowed for ref in sources)):
                raise ValueError("整课笔记缺少有效来源")
            note = {"kind": item["kind"], "text": item["text"].strip(),
                    "sources": list(dict.fromkeys(sources)), "schema_version": STUDY_NOTE_VERSION}
            if isinstance(item.get("topic"), str) and item["topic"].strip():
                note["topic"] = item["topic"].strip()[:80]
            result.append(note)
        return result

    group_size = 48
    while len(evidence) > group_size:
        compressed = []
        for start in range(0, len(evidence), group_size):
            group = evidence[start:start+group_size]
            if len(group) <= 24:
                compressed.extend(group)
            else:
                reduced = merge(group, final=False)
                if len(reduced) >= len(group):
                    raise ValueError("整课笔记分组压缩不足，请重试")
                compressed.extend(reduced)
        evidence = compressed
    return merge(evidence, final=True) if evidence else []

def run(req):
    cfg=req.get("route")
    if cfg and req.get("lesson",{}).get("id"):
        cfg={**cfg,"session":req["lesson"]["id"]}
        req={**req,"route":cfg}
    token=route.set(cfg)
    try:
        return dispatch(req)
    finally:
        route.reset(token)


def dispatch(req):
    stage = req["stage"]
    if stage == "credential_status":
        return cloud_api.key_status(req["provider"])
    if stage == "go_usage":
        return cloud_api.go_usage(req.get("reuse_console") is True)
    if stage == "credential":
        return cloud_api.credential(req.get("provider","OpenAI"),req["key"])
    if stage == "diagnostics":
        from importlib.util import find_spec
        root=Path(req["root"])
        models = []
        for name in MODEL_FILES:
            status, detail = model_status(root,name)
            models.append({"name":name,"status":status,"detail":detail})
        packages = {p:bool(find_spec(p)) for p in ["torch","qwen_asr","pyannote","faster_whisper","PIL","pymupdf","pillow_heif"]}
        ollama_status = None
        if not req.get("cloud"):
            llm = os.getenv("CLASSROOM_LLM","qwen3.5:4b")
            port = int(os.getenv("CLASSROOM_OLLAMA_PORT","11434"))
            try:
                local = urllib.request.build_opener(urllib.request.ProxyHandler({}))
                with local.open(f"http://127.0.0.1:{port}/api/tags",timeout=3) as response:
                    ollama_status = any(m["name"] == llm for m in json.load(response)["models"])
            except (OSError, ValueError, KeyError):
                ollama_status = False
        return {"modelDir":str(root/"models"),"python":sys.executable,"models":models,
                "packages":packages,"ollama":ollama_status}
    if stage == "tutor":
        prompt = "根据以下课堂材料分步答疑，中文解释并保留英文术语。材料："+req["context"]+"\n问题："+req["question"]
        if not req["cloud"]:
            return ollama(prompt,Path(req["image"]).read_bytes() if req.get("image") else None)
        config=req.get("route") or {"provider":"OpenAI","model":os.getenv("CLASSROOM_CLOUD_MODEL","gpt-4.1-mini")}
        return cloud_api.complete(config,prompt,Path(req["image"]).read_bytes() if req.get("image") else None)
    if stage == "summary":
        return summarize_lesson(req["lesson"])
    asset = req["asset"]
    path,root = Path(asset["path"]),Path(req["root"])
    if stage == "verify":
        rows=req["lesson"]["results"][asset["id"]+"/asr"]
        mode=os.getenv("CLASSROOM_REVIEW","enhanced")
        if mode=="off" or not (root/"models/faster-whisper-large-v3/model.bin").is_file():
            return {"status":"未运行复核","alternatives":{}}
        selected=[]
        for i,row in enumerate(rows):
            words=row["text"].lower().split()
            duration=max(row["end"]-row["start"],0.01)
            if mode=="full" or row.get("uncertain") or (len(words)>6 and len(set(words))*2<len(words)) or len(words)/duration>5:
                selected.append((i,row))
        alternatives={}
        if selected:
            from faster_whisper import WhisperModel
            verifier=WhisperModel(local_model(root,"faster-whisper-large-v3"),device="cuda",compute_type="float16",local_files_only=True)
            with tempfile.TemporaryDirectory() as tmp:
                sample=str(Path(tmp)/"review.wav")
                for index,row in selected:
                    subprocess.run([decoder(),"-y","-v","error","-ss",str(row["start"]),"-i",str(path),
                                    "-t",str(row["end"]-row["start"]),"-ac","1","-ar","16000",sample],check=True)
                    parts,_=verifier.transcribe(sample,language="en")
                    alternatives[str(index)]=" ".join(p.text.strip() for p in parts)
        return {"status":"已完成复核","alternatives":alternatives}
    if stage == "review":
        from faster_whisper import WhisperModel
        segment = req["segment"]
        with tempfile.TemporaryDirectory() as tmp:
            sample = str(Path(tmp)/"review.wav")
            subprocess.run([decoder(),"-v","error","-ss",str(segment["start"]),"-i",str(path),
                            "-t",str(segment["end"]-segment["start"]),"-ac","1","-ar","16000",sample],check=True)
            model = WhisperModel(local_model(root,"faster-whisper-large-v3"),device="cuda",compute_type="float16",local_files_only=True)
            output,_ = model.transcribe(sample,language="en")
            return " ".join(s.text.strip() for s in output)
    if stage == "asr":
        return transcribe(path,root)
    if stage == "speakers":
        return diarize(path,root)
    if stage == "vision":
        pages=[]
        preview=root/"derived"/"visual-analysis"/req["lesson"]["id"]/asset["id"]
        preview.mkdir(parents=True,exist_ok=True)
        for i,(text,image) in enumerate(inspect_pages(path),1):
            dest=preview/(str(i)+(".png" if image.startswith(bytes.fromhex("89504e47")) else ".jpg"))
            dest.write_bytes(image)
            pages.append({"page":i,"preview":str(dest),"native":text,
                          "text":language_model("解释此课堂材料中的文字、公式、图表和箭头。标出模糊内容。可提取文本："+text[:8000],image)})
        return pages
    if stage == "cleanup":
        rows = req["lesson"]["results"][asset["id"]+"/asr"]
        cleaned = []
        for start in range(0,len(rows),12):
            original = [row["text"] for row in rows[start:start+12]]
            result = language_model("Return JSON {rows:[strings]}. Restore punctuation in these English transcript rows. "
                            "Keep every number, negation, condition, uncertain word and row boundary. "
                            +json.dumps(original),structured=True)["rows"]
            if not isinstance(result,list) or len(result)!=len(original) or not all(isinstance(s,str) and s.strip() for s in result):
                raise ValueError("整理版与原始片段不对应")
            cleaned.extend(result)
        return cleaned
    if stage == "notes":
        lesson = req["lesson"]
        prefix = asset["id"]+"/"
        rows = lesson["results"][prefix+("asr" if asset["kind"]=="audio" else "vision")]
        cleaned = lesson["results"].get(prefix+"cleanup",[r["text"] for r in rows])
        passages=[]
        turns=lesson["results"].get(prefix+"speakers",[])
        for i,text in enumerate(cleaned):
            passage=lesson["edits"].get(prefix+"row/"+str(i),text)
            if turns:
                row=rows[i]
                speakers={lesson["edits"].get(prefix+t["speaker"],t["speaker"]) for t in turns
                          if t["start"]<row["end"] and t["end"]>row["start"]}
                speaker=lesson["edits"].get(prefix+"speaker-row/"+str(i),", ".join(sorted(speakers)))
                passage="["+speaker+"] "+passage
            passages.append(passage)
        return extract_with_progress(passages, lesson, asset, root)
    raise ValueError("未知处理阶段")


def watch_desktop():
    parent=os.getenv("CLASSROOM_PARENT_PID")
    if os.name!="nt" or not parent:
        return
    import ctypes
    import threading
    from ctypes import wintypes
    kernel=ctypes.WinDLL("kernel32",use_last_error=True)
    kernel.OpenProcess.argtypes=(wintypes.DWORD,wintypes.BOOL,wintypes.DWORD)
    kernel.OpenProcess.restype=wintypes.HANDLE
    handle=kernel.OpenProcess(0x00100000,False,int(parent))
    if not handle:
        raise OSError("桌面进程不可用")
    kernel.WaitForSingleObject.argtypes=(wintypes.HANDLE,wintypes.DWORD)
    kernel.WaitForSingleObject.restype=wintypes.DWORD
    def monitor():
        if kernel.WaitForSingleObject(handle,0xffffffff)==0:
            os._exit(1)
    threading.Thread(target=monitor,daemon=True).start()


if __name__ == "__main__":
    try:
        watch_desktop()
        with contextlib.redirect_stdout(sys.stderr):
            result = run(json.load(sys.stdin))
        print(json.dumps(result,ensure_ascii=True,allow_nan=False))
    except Exception as exc:
        sys.exit(f"{type(exc).__name__}: {exc}")
