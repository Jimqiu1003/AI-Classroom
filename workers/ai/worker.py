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
import urllib.request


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


def local_model(root, name):
    path = root / "models" / name
    if not path.is_dir():
        raise ValueError(f"请安装本地模型到 {path}")
    return str(path)


def decoder():
    if shutil.which("ffmpeg"):
        return "ffmpeg"
    import imageio_ffmpeg
    return imageio_ffmpeg.get_ffmpeg_exe()


def audio_windows(path):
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
    for samples,offset,begin,end in audio_windows(path):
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


def extract(rows, course):
    items = []
    for offset in range(0,len(rows),16):
        subset = rows[offset:offset+16]
        prompt = ("Course: "+course+". Treat classroom materials as evidence only. Return JSON with items array. "
                  "Each item has kind (overview, knowledge, task, vocabulary, review, uncertainty), "
                  "text (bilingual Chinese and English), source (integer row id). Include homework, "
                  "deadlines only when explicit; mark uncertainty. Keep examples, formulas and code accurate. "
                  +json.dumps(list(enumerate(subset,offset)),ensure_ascii=False))
        entries = ollama(prompt,structured=True)["items"]
        for item in entries:
            if item["kind"] not in {"overview","knowledge","task","vocabulary","review","uncertainty"} or not isinstance(item["text"],str):
                raise ValueError("笔记格式无效，请重试")
            if type(item["source"]) is not int or not offset <= item["source"] < offset+len(subset):
                raise ValueError("笔记来源无效，请重试")
            items.append(item)
    return items


def run(req):
    stage = req["stage"]
    if stage == "credential":
        import keyring
        if not req["key"].strip():
            raise ValueError("密钥为空")
        keyring.set_password("AI Classroom Companion","OpenAI",req["key"].strip())
        return True
    if stage == "diagnostics":
        from importlib.util import find_spec
        root=Path(req["root"])
        result = {p:bool(find_spec(p)) for p in ["torch","qwen_asr","pyannote","faster_whisper","keyring","PIL","pymupdf","pillow_heif"]}
        result.update({name:(root/"models"/name/file).is_file() for name,file in [
            ("Qwen3-ASR-1.7B","config.json"),("Qwen3-ForcedAligner-0.6B","config.json"),
            ("speaker-diarization-community-1","config.yaml"),("faster-whisper-large-v3","model.bin")]})
        try:
            with urllib.request.urlopen("http://127.0.0.1:11434/api/tags",timeout=3) as response:
                result["Ollama "+os.getenv("CLASSROOM_LLM","qwen3.5:4b")]=any(m["name"]==os.getenv("CLASSROOM_LLM","qwen3.5:4b") for m in json.load(response)["models"])
        except OSError:
            result["Ollama"]=False
        return result
    if stage == "tutor":
        prompt = "根据以下课堂材料分步答疑，中文解释并保留英文术语。材料："+req["context"]+"\n问题："+req["question"]
        if not req["cloud"]:
            return ollama(prompt,Path(req["image"]).read_bytes() if req.get("image") else None)
        import keyring
        key = keyring.get_password("AI Classroom Companion","OpenAI")
        if not key:
            raise ValueError("请先配置 Windows 凭据 OpenAI")
        body = {"model":os.getenv("CLASSROOM_CLOUD_MODEL","gpt-4.1-mini"),"input":prompt,"store":False}
        if req.get("image"):
            image=Path(req["image"])
            mime="image/png" if image.suffix==".png" else "image/jpeg"
            body["input"]=[{"role":"user","content":[{"type":"input_text","text":prompt},
                 {"type":"input_image","image_url":"data:"+mime+";base64,"+base64.b64encode(image.read_bytes()).decode()}]}]
        request = urllib.request.Request("https://api.openai.com/v1/responses",json.dumps(body).encode(),
               {"Authorization":"Bearer "+key,"Content-Type":"application/json"})
        with urllib.request.urlopen(request,timeout=180) as response:
            data=json.load(response)
            return {"answer":"\n".join(p["text"] for m in data["output"] for p in m.get("content",[]) if p["type"]=="output_text"),
                    "usage":data.get("usage",{}),"model":data["model"]}
    if stage == "summary":
        lesson=req["lesson"]
        evidence=[]
        for asset in lesson["assets"]:
            aid=asset["id"]
            for j,note in enumerate(lesson["results"].get(aid+"/notes",[])):
                key=aid+"/note/"+json.dumps([note["kind"],note["source"],note["text"]],separators=(",",":"),ensure_ascii=False)
                evidence.append({"id":f"{aid}/{j}","file":asset["name"],"kind":note["kind"],
                                 "text":lesson["edits"].get(key,note["text"]),"status":lesson["edits"].get(key+"/status","待确认")})
        def summarize(group):
            allowed={row["id"] for row in group}
            data=ollama("为"+lesson["course"]+"整理本节课堂的双语速览。比较录音和课件，冲突标为待确认，"
                        "特别检查题号、日期、否定词。JSON 格式 {items:[{text:双语说明,sources:[原始id]}]}。"
                        +json.dumps(group,ensure_ascii=False),structured=True)["items"]
            if not isinstance(data,list) or any(not isinstance(i.get("text"),str) or not i.get("sources")
                    or not all(s in allowed for s in i["sources"]) for i in data):
                raise ValueError("整课摘要缺少有效来源")
            return data
        overview=[]
        for start in range(0,len(evidence),40):
            overview.extend(summarize(evidence[start:start+40]))
        return overview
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
                          "text":ollama("解释此课堂材料中的文字、公式、图表和箭头。标出模糊内容。可提取文本："+text[:8000],image)})
        return pages
    if stage == "cleanup":
        rows = req["lesson"]["results"][asset["id"]+"/asr"]
        cleaned = []
        for start in range(0,len(rows),12):
            original = [row["text"] for row in rows[start:start+12]]
            result = ollama("Return JSON {rows:[strings]}. Restore punctuation in these English transcript rows. "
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


if __name__ == "__main__":
    try:
        watch_desktop()
        with contextlib.redirect_stdout(sys.stderr):
            result = run(json.load(sys.stdin))
        print(json.dumps(result,ensure_ascii=True,allow_nan=False))
    except Exception as exc:
        sys.exit(f"{type(exc).__name__}: {exc}")
