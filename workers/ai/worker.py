"""One local inference stage per process. stdout is reserved for the JSON result."""
import base64
import shutil
import contextlib
import hashlib
import math
import uuid
import io
import json
import os
from pathlib import Path
import subprocess
import threading
import sys
import tempfile
import urllib.request


from contextvars import ContextVar
sys.path.insert(0,str(Path(__file__).resolve().parent))
import cloud_api

route = ContextVar("llm_route",default=None)
ipc_request_id = ContextVar("ipc_request_id", default=None)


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
    "faster-whisper-small.en": ("config.json", "model.bin", "tokenizer.json"),
}


def model_store(req):
    """Weights are shared by every classroom library, so a request may name that
    store explicitly. Older callers kept them inside the library they named."""
    shared = req.get("models")
    return Path(shared) if shared else Path(req["root"]) / "models"


def model_folder(models, name):
    active = models / ".active" / (name + ".json")
    if not active.is_file():
        return models / name
    version = json.loads(active.read_text(encoding="utf-8"))["version"]
    if (
        not isinstance(version, str) or not 0 < len(version) <= 80
        or not version[0].isalnum() or not version.isascii()
        or not all(c.isalnum() or c in "._-" for c in version) or version.endswith(".")
    ):
        raise ValueError("已启用的模型版本记录无效")
    return models / ".versions" / name / version


def model_status(models, name):
    try:
        folder = model_folder(models, name)
    except (OSError, ValueError, KeyError, TypeError):
        return "config_error", "已启用的模型版本记录无效"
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


# Identity is checked once per unchanged installed version in a Worker session.
# Older hand-installed directories have no size/digest inventory.
_verified_models = {}


def verify_managed_model(folder):
    manifest = folder / ".classroom-model.json"
    if not manifest.is_file():
        return
    root = folder.resolve()
    try:
        raw = manifest.read_bytes()
        files = json.loads(raw)["files"]
        if not isinstance(files, list) or not files:
            raise ValueError("empty manifest")
        records = []
        for item in files:
            relative = Path(item["path"])
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError("invalid path")
            path = (folder / relative).resolve(strict=True)
            if not path.is_relative_to(root):
                raise ValueError("invalid location")
            stat = path.stat()
            if stat.st_size != item["bytes"]:
                raise ValueError("wrong size")
            records.append((path, stat.st_size, stat.st_mtime_ns, item["sha256"]))
        identity = (hashlib.sha256(raw).hexdigest(), tuple(records))
        if _verified_models.get(root) != identity:
            for path, _, _, expected in records:
                with path.open("rb") as file:
                    if hashlib.file_digest(file, "sha256").hexdigest().lower() != expected.lower():
                        raise ValueError("wrong digest")
            _verified_models[root] = identity
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        raise ValueError("已启用的模型与下载清单不一致，请在模型中心重新校验或安装") from None


def local_model(models, name):
    status, detail = model_status(models,name)
    if status != "found":
        raise ValueError(f"{models / name} · {detail}")
    folder = model_folder(models, name)
    verify_managed_model(folder)
    return str(folder)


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


ASR_CHECKPOINT_VERSION = 1


def model_digest(directory):
    hasher = hashlib.sha256()
    root = Path(directory)
    for path in sorted(root.rglob("*")):
        if path.is_file() and path.suffix.lower() in {".bin", ".safetensors", ".json"}:
            hasher.update(path.relative_to(root).as_posix().encode())
            with path.open("rb") as source:
                hasher.update(hashlib.file_digest(source, "sha256").digest())
    return hasher.hexdigest()


def checkpoint_directory(root, run, asset):
    try:
        run = str(uuid.UUID(run))
        asset = str(uuid.UUID(asset))
    except (ValueError, TypeError, AttributeError):
        return None
    root = root.resolve()
    checkpoint = root / "cache" / "asr-checkpoints" / run / asset
    if checkpoint.resolve() != checkpoint:
        raise ValueError("ASR checkpoint directory contains a link")
    checkpoint.mkdir(parents=True, exist_ok=True)
    return checkpoint


def read_chunk(checkpoint, key):
    try:
        path = checkpoint / (key + ".json")
        if path.is_symlink():
            return None
        with path.open("rb") as stream:
            raw = stream.read(4 * 1024 * 1024 + 1)
            if len(raw) > 4 * 1024 * 1024:
                return None
            data = json.loads(raw)
        payload = data["payload"]
        seal = hashlib.sha256(json.dumps(payload, ensure_ascii=True, allow_nan=False).encode()).hexdigest()
        if data["key"] != key or data["sha256"] != seal or not isinstance(payload["text"], str):
            return None
        if not isinstance(payload["words"], list):
            return None
        for item in payload["words"]:
            if (not isinstance(item, list) or len(item) != 3 or not isinstance(item[2], str)
                or not all(isinstance(x, (int, float)) and not isinstance(x, bool) and math.isfinite(x)
                           for x in item[:2]) or not 0 <= item[0] <= item[1]):
                return None
        return payload
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return None


def write_chunk(checkpoint, key, payload):
    seal = hashlib.sha256(json.dumps(payload, ensure_ascii=True, allow_nan=False).encode()).hexdigest()
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=checkpoint,
                                         suffix=".partial", delete=False) as output:
            temporary = Path(output.name)
            json.dump({"key": key, "sha256": seal, "payload": payload}, output,
                      ensure_ascii=True, allow_nan=False)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, checkpoint / (key + ".json"))
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)

def transcribe(path, models, checkpoint=None):
    engine = os.getenv("CLASSROOM_ASR", "qwen")
    if engine in {"whisper", "starter"}:
        from faster_whisper import WhisperModel
        starter = engine == "starter"
        model_name = "faster-whisper-small.en" if starter else "faster-whisper-large-v3"
        model = WhisperModel(local_model(models, model_name),
                             device="cpu" if starter else "cuda",
                             compute_type="int8" if starter else "float16",
                             local_files_only=True)
        parts, _ = model.transcribe(str(path), language="en", word_timestamps=True)
        return [{"start": s.start, "end": s.end, "text": s.text,
                 "words": [[w.start, w.end, w.word] for w in s.words or []]} for s in parts]

    asr_model = local_model(models, "Qwen3-ASR-1.7B")
    aligner = local_model(models, "Qwen3-ForcedAligner-0.6B")
    context = (model_digest(asr_model), model_digest(aligner)) if checkpoint else None
    model = None
    segments = []
    duration = 0.0

    def decoded(seconds):
        nonlocal duration
        duration = seconds

    for samples, offset, begin, end in audio_windows(path, decoded):
        key = None
        payload = None
        if checkpoint:
            key_data = (ASR_CHECKPOINT_VERSION, context, offset, begin, end,
                        hashlib.sha256(samples.tobytes()).hexdigest())
            key = hashlib.sha256(json.dumps(key_data).encode()).hexdigest()
            payload = read_chunk(checkpoint, key)
        if payload is None:
            if model is None:
                import torch
                from qwen_asr import Qwen3ASRModel
                model = Qwen3ASRModel.from_pretrained(
                    asr_model, dtype=torch.float16, device_map="cuda:0",
                    max_inference_batch_size=1, forced_aligner=aligner,
                    forced_aligner_kwargs={"dtype": torch.float16, "device_map": "cuda:0"},
                )
            output = model.transcribe(audio=(samples, 16000), language="English", return_time_stamps=True)[0]
            payload = {"text": output.text, "words": [
                [word.start_time, word.end_time, word.text] for word in output.time_stamps or []
            ]}
            if checkpoint:
                write_chunk(checkpoint, key, payload)

        for start, finish, text in payload["words"]:
            start, finish = offset + start, offset + finish
            if not begin <= (start + finish) / 2 < end:
                continue
            if not segments or start - segments[-1]["start"] > 12:
                segments.append({"start": start, "end": finish, "text": "", "words": []})
            row = segments[-1]
            row["end"] = max(row["end"], finish)
            row["words"].append([start, finish, text])
            row["text"] = " ".join(word[2] for word in row["words"])
        if payload["text"].strip() and not payload["words"]:
            segments.append({"start": begin, "end": end, "text": payload["text"], "words": [], "uncertain": True})
        if duration > 0:
            print("\nCLASSROOM_PROGRESS " + json.dumps({
                "covered": end, "duration": duration, "id": ipc_request_id.get()
            }), file=sys.stderr, flush=True)
    return segments


def classroom_transcript(result):
    """Map provider sentences, aligned words and anonymous speakers to the local contract."""
    rows, speakers = [], []
    try:
        for track in result["transcript"]["transcripts"]:
            for sentence in track["sentences"]:
                start = sentence["begin_time"] / 1000
                end = sentence["end_time"] / 1000
                if not 0 <= start < end or not isinstance(sentence["text"], str):
                    raise ValueError("invalid sentence")
                words = [
                    [word["begin_time"] / 1000, word["end_time"] / 1000,
                     word["text"] + word.get("punctuation", "")]
                    for word in sentence.get("words", [])
                ]
                if any(not 0 <= left <= right for left, right, _ in words):
                    raise ValueError("invalid word")
                rows.append({"start": start, "end": end, "text": sentence["text"], "words": words})
                speaker = sentence.get("speaker_id")
                if type(speaker) is int and speaker >= 0:
                    speakers.append({"start": start, "end": end, "speaker": f"SPEAKER_{speaker:02d}"})
        if not rows:
            raise ValueError("empty transcript")
    except (KeyError, TypeError, ValueError):
        raise cloud_api.CloudFailure("百炼转写结果缺少有效的文本或时间戳", cloud_api.RESPONSE_COMPLETE) from None
    rows.sort(key=lambda item: (item["start"], item["end"]))
    speakers.sort(key=lambda item: (item["start"], item["end"]))
    return {"rows": rows, "speakers": speakers, "usage": result["usage"]}


def diarize(path, models):
    import torch
    from pyannote.audio import Pipeline
    pipe = Pipeline.from_pretrained(local_model(models,"speaker-diarization-community-1"))
    pipe.to(torch.device("cuda"))
    import numpy as np
    samples = subprocess.check_output([decoder(),"-v","error","-i",str(path),
                                       "-ac","1","-ar","16000","-f","f32le","pipe:1"])
    waveform = torch.from_numpy(np.frombuffer(samples, dtype="<f4").copy()).unsqueeze(0)
    result = pipe({"waveform":waveform,"sample_rate":16000})
    return [{"start":s.start,"end":s.end,"speaker":who}
            for s,_,who in result.speaker_diarization.itertracks(yield_label=True)]


def find_soffice():
    configured = os.environ.get("CLASSROOM_SOFFICE")
    if configured:
        return shutil.which(configured)
    command = shutil.which("soffice")
    if command:
        return command
    for variable in ("ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"):
        root = os.environ.get(variable)
        if root:
            candidate = Path(root) / "LibreOffice" / "program" / "soffice.exe"
            if candidate.is_file():
                return str(candidate)
    return None


def inspect_pages(path):
    with tempfile.TemporaryDirectory() as tmp:
        if path.suffix.lower() == ".pptx":
            soffice = find_soffice()
            if soffice is None:
                raise ValueError("处理 PPTX 需先安装 LibreOffice，或将课件另存为 PDF")
            subprocess.run([soffice,
                            "-env:UserInstallation="+(Path(tmp)/"profile").as_uri(),
                            "--headless","--convert-to","pdf","--outdir",tmp,str(path)],check=True)
            path = Path(tmp)/(path.stem+".pdf")
        if path.suffix.lower() == ".pdf":
            import pymupdf as fitz
            with fitz.open(path) as doc:
                for page in doc:
                    scale = min(2,1600/max(page.rect.width,page.rect.height))
                    yield page.get_text(),page.get_pixmap(matrix=fitz.Matrix(scale,scale)).tobytes("png")
        else:
            from PIL import Image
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
               "vocabulary", "task", "review", "uncertainty")


def extract(rows, course):
    items = []
    for offset in range(0, len(rows), 16):
        subset = rows[offset:offset+16]
        prompt = (
            f"Course: {course}. Study notes extraction v{STUDY_NOTE_VERSION}. Treat provided material as evidence. "
            "Return JSON with an items array (empty if nothing is worth keeping). Each item has kind "
            f"({', '.join(STUDY_KINDS)}), bilingual Chinese/English text, and source (integer row id). "
            "Skip unrelated side chat, roll call, seating and administrative housekeeping. Keep useful student "
            "questions, teacher corrections, definitions, examples, analogies, code, formulas and explicit "
            "homework. Preserve exact requirements, negation and any stated deadlines. Do not infer deadlines. "
            "Do not turn routine transcription doubt into a review item. Evidence rows follow:\n"
            + json.dumps(list(enumerate(subset, offset)), ensure_ascii=False)
        )
        data = language_model(prompt, structured=True)
        entries = data.get("items") if isinstance(data, dict) else None
        if not isinstance(entries, list):
            raise ValueError("笔记格式无效，请重试")
        for item in entries:
            if (not isinstance(item, dict) or item.get("kind") not in STUDY_KINDS
                    or not isinstance(item.get("text"), str) or not item["text"].strip()):
                raise ValueError("笔记格式无效，请重试")
            source = item.get("source")
            if type(source) is not int or not offset <= source < offset + len(subset):
                raise ValueError("笔记来源无效，请重试")
            items.append({"kind": item["kind"], "text": item["text"], "source": source})
    return items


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
                "status": lesson["edits"].get(key+"/status", "待确认"),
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
            "列出截止时间，缺失时写「未说明截止时间」。优先采用人工修订与教师明确更正。"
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

def publish_directory(staging, final):
    """Swap a fully written staging directory into place with one rename."""
    retired = None
    if final.exists():
        retired = final.with_name(final.name + ".retired-" + uuid.uuid4().hex)
        final.rename(retired)
    try:
        staging.rename(final)
    except BaseException:
        if retired is not None:
            retired.rename(final)
        raise
    if retired is not None:
        shutil.rmtree(retired, ignore_errors=True)


def run(req):
    cfg=req.get("route")
    if cfg and cfg.get("provider") == "DashScope":
        cfg = dict(cfg, credentials=req.get("credentials"))
        req = dict(req, route=cfg)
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
    if stage == "speech_connection":
        return cloud_api.speech_connection(req["credentials"], req["request"])
    if stage == "go_usage":
        return cloud_api.go_usage(req.get("reuse_console") is True)
    if stage == "credential":
        return cloud_api.credential(req.get("provider","OpenAI"),req["key"])
    if stage == "cloud_document_readiness":
        from importlib.util import find_spec
        suffixes = {Path(asset["path"]).suffix.lower() for asset in req["assets"] if asset["kind"] != "audio"}
        if ".pptx" in suffixes and find_soffice() is None:
            raise ValueError("处理 PPTX 需先安装 LibreOffice，或将课件另存为 PDF")
        if suffixes.intersection({".pdf", ".pptx"}) and not find_spec("pymupdf"):
            raise ValueError("缺少 PDF 预处理组件。可先单独导入录音，或配置课件预处理环境")
        pictures = suffixes.difference({".pdf", ".pptx"})
        if pictures and not find_spec("PIL"):
            raise ValueError("缺少图片预处理组件。可先单独导入录音，或配置课件预处理环境")
        if ".heic" in pictures and not find_spec("pillow_heif"):
            raise ValueError("请先将 HEIC 图片转换为 JPEG 或配置 HEIC 预处理组件")
        return True
    if stage == "diagnostics":
        from importlib.util import find_spec
        weights = model_store(req)
        profile = os.getenv("CLASSROOM_ASR", "qwen")
        if profile == "cloud":
            names, dependencies = (), ()
        elif profile == "starter":
            names, dependencies = ("faster-whisper-small.en",), ("faster_whisper",)
        elif profile == "whisper":
            names = ("faster-whisper-large-v3", "speaker-diarization-community-1")
            dependencies = ("torch", "pyannote", "faster_whisper")
        else:
            names = ("Qwen3-ASR-1.7B", "Qwen3-ForcedAligner-0.6B", "speaker-diarization-community-1")
            dependencies = ("torch", "qwen_asr", "pyannote")
        found = []
        for name in names:
            status, detail = model_status(weights,name)
            found.append({"name":name,"status":status,"detail":detail})
        packages = {name: bool(find_spec(name)) for name in dependencies}
        ollama_status = None
        if profile not in ("starter", "cloud") and not req.get("cloud"):
            llm = os.getenv("CLASSROOM_LLM","qwen3.5:4b")
            port = int(os.getenv("CLASSROOM_OLLAMA_PORT","11434"))
            try:
                local = urllib.request.build_opener(urllib.request.ProxyHandler({}))
                with local.open(f"http://127.0.0.1:{port}/api/tags",timeout=3) as response:
                    ollama_status = any(m["name"] == llm for m in json.load(response)["models"])
            except (OSError, ValueError, KeyError):
                ollama_status = False
        return {"modelDir":str(weights),"python":sys.executable,"models":found,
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
    models=model_store(req)
    if stage == "verify":
        rows=req["lesson"]["results"][asset["id"]+"/asr"]
        mode=os.getenv("CLASSROOM_REVIEW","enhanced")
        if mode=="off" or not (model_folder(models, "faster-whisper-large-v3") / "model.bin").is_file():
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
            verifier=WhisperModel(local_model(models,"faster-whisper-large-v3"),device="cuda",compute_type="float16",local_files_only=True)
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
            model = WhisperModel(local_model(models,"faster-whisper-large-v3"),device="cuda",compute_type="float16",local_files_only=True)
            output,_ = model.transcribe(sample,language="en")
            return " ".join(s.text.strip() for s in output)
    if stage == "asr":
        if (req.get("route") or {}).get("provider") == "DashScope":
            result = cloud_api.classroom_audio(req["credentials"], req["route"], path, asset["sha256"])
            return classroom_transcript(result)
        checkpoint = checkpoint_directory(root, req.get("run_id"), asset["id"]) if (
            req.get("run_id") and os.getenv("CLASSROOM_ASR", "qwen") == "qwen"
        ) else None
        return transcribe(path, models, checkpoint)
    if stage == "speakers":
        return diarize(path,models)
    if stage == "vision":
        # Pages are rendered into a staging directory and published with a single
        # rename, so an interrupted run never leaves half a lesson of previews in
        # the directory that the reader and the tutor both trust.
        lesson_root = root / "derived" / "visual-analysis" / req["lesson"]["id"]
        lesson_root.mkdir(parents=True, exist_ok=True)
        final = lesson_root / asset["id"]
        for leftover in lesson_root.glob(asset["id"] + ".*"):
            if leftover.is_dir() and (".partial-" in leftover.name or ".retired-" in leftover.name):
                shutil.rmtree(leftover, ignore_errors=True)
        staging = lesson_root / (asset["id"] + ".partial-" + uuid.uuid4().hex)
        staging.mkdir()
        try:
            pages = []
            for i, (text, image) in enumerate(inspect_pages(path), 1):
                name = str(i) + (".png" if image.startswith(b"\x89PNG") else ".jpg")
                (staging / name).write_bytes(image)
                pages.append({"page": i, "preview": str(final / name), "native": text,
                              "text": language_model("解释此课堂材料中的文字、公式、图表和箭头。标出模糊内容。可提取文本：" + text[:8000], image)})
            publish_directory(staging, final)
            return pages
        except BaseException:
            shutil.rmtree(staging, ignore_errors=True)
            raise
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
        return extract(passages,lesson["course"])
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


# Kept in step with the version in workers/ai/pyproject.toml: a run record names
# the worker build that produced an artifact, so both must move together.
WORKER_VERSION = "2.5.0"

IPC_VERSION = 2
MAX_IPC_FRAME = 32 * 1024 * 1024
# The desktop treats a silent worker as lost. A stage that loads a model or waits
# on a provider can outlast any fixed reply timeout, so the worker says it is
# still alive instead of the desktop guessing.
HEARTBEAT_SECONDS = 5

_write_lock = threading.Lock()


def read_frame(stream):
    line = stream.readline(MAX_IPC_FRAME + 1)
    if not line:
        return None
    if len(line) > MAX_IPC_FRAME or not line.endswith(b"\n"):
        raise ValueError("IPC frame is incomplete or exceeds its limit")
    frame = json.loads(line)
    if not isinstance(frame, dict):
        raise ValueError("IPC frame must be an object")
    return frame


def write_frame(frame, stream=None):
    line = json.dumps(frame, ensure_ascii=True, allow_nan=False)
    if len(line) + 1 > MAX_IPC_FRAME:
        raise ValueError("IPC response exceeds its limit")
    # Whole frames only: the heartbeat thread writes the same stream while a
    # request runs. The caller may pin the stream, which is what keeps the
    # heartbeat on stdout even after run() redirects stdout to stderr.
    with _write_lock:
        out = stream if stream is not None else sys.stdout
        out.write(line + "\n")
        out.flush()


def start_heartbeat(request_id):
    """Report liveness until the returned event is set."""
    stop = threading.Event()
    # Captured now: inside run() stdout points at stderr so that print() from
    # model code cannot corrupt the frame stream.
    out = sys.stdout

    def beat():
        while not stop.wait(HEARTBEAT_SECONDS):
            try:
                write_frame({"type": "heartbeat", "version": IPC_VERSION, "id": request_id}, out)
            except Exception:
                return

    threading.Thread(target=beat, daemon=True).start()
    return stop


def serve_jsonl(stream):
    hello = read_frame(stream)
    # Only the envelope matters: a newer desktop may ask for extra capabilities.
    if hello is None or hello.get("type") != "hello" or hello.get("version") != IPC_VERSION:
        raise ValueError("Unsupported worker IPC handshake")
    # This worker can be swapped out on its own, so every reply names the build
    # and note schema that produced the results the desktop is about to store.
    write_frame({"type": "hello", "version": IPC_VERSION,
                 "worker_version": WORKER_VERSION, "note_schema": STUDY_NOTE_VERSION})

    while True:
        frame = read_frame(stream)
        if frame is None:
            return
        request = frame.get("request")
        request_id = frame.get("id")
        if (
            frame.get("type") != "request" or frame.get("version") != IPC_VERSION
            or not isinstance(request_id, str) or not 0 < len(request_id) <= 64
            or not isinstance(request, dict)
        ):
            raise ValueError("Invalid worker request envelope")
        reply = {"version": IPC_VERSION, "id": request_id}
        token = ipc_request_id.set(request_id)
        stop_heartbeat = start_heartbeat(request_id)
        try:
            with contextlib.redirect_stdout(sys.stderr):
                result = run(request)
            write_frame({**reply, "type": "result", "data": result})
        except Exception as exc:
            frame = {**reply, "type": "error", "message": f"{type(exc).__name__}: {exc}"[:2000]}
            # A cloud failure knows where it stopped; the desktop needs that to
            # decide whether the request may ever be resent. Everything else
            # reports no phase, which the desktop reads as unresolved.
            phase = getattr(exc, "phase", None)
            if isinstance(phase, str):
                frame["phase"] = phase
            http = getattr(exc, "http", None)
            if isinstance(http, int):
                frame["http"] = http
            write_frame(frame)
        finally:
            stop_heartbeat.set()
            ipc_request_id.reset(token)

if __name__ == "__main__":
    try:
        watch_desktop()
        if "--jsonl" in sys.argv[1:]:
            serve_jsonl(sys.stdin.buffer)
            sys.exit(0)
        with contextlib.redirect_stdout(sys.stderr):
            result = run(json.load(sys.stdin))
        print(json.dumps(result,ensure_ascii=True,allow_nan=False))
    except Exception as exc:
        sys.exit(f"{type(exc).__name__}: {exc}")
