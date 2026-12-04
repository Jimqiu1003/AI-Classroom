"""Cloud LLM adapters using the Windows credential store and standard library."""
import base64
import ctypes
from ctypes import wintypes as wt
import json
import os
from pathlib import Path
import re
import socket
import ssl
import tempfile
import uuid
import urllib.error
import urllib.request
from urllib.parse import urlsplit

ENDPOINTS = {
    "DeepSeek": "https://api.deepseek.com/chat/completions",
    "OpenCode": "https://opencode.ai/inference/openai/v1/responses",
    "OpenCode Go": "https://opencode.ai/inference/go/openai/v1",
    "OpenAI": "https://api.openai.com/v1/responses",
}

# Phases describe where a request stopped, which is what decides whether the
# desktop may ever resend it:
#   pre_send          provably never left this machine      -> safe to resend
#   response          a full status line came back           -> the code decides
#   response_partial  status line read, body did not arrive  -> billing unknown
#   response_complete the provider finished and answered     -> already paid for
#   ambiguous         no proof either way                    -> billing unknown
PRE_SEND = "pre_send"
RESPONSE = "response"
RESPONSE_PARTIAL = "response_partial"
RESPONSE_COMPLETE = "response_complete"
AMBIGUOUS = "ambiguous"


class CloudFailure(RuntimeError):
    """A cloud request failure that keeps the phase it happened in.

    The phase is the only honest answer to "may this be resent". Collapsing every
    failure into one message loses it, which is why the desktop reads this field
    instead of the text.
    """

    def __init__(self, message, phase, http=None):
        super().__init__(message)
        self.phase = phase
        self.http = http
        self.retryable = phase == PRE_SEND


class Credential(ctypes.Structure):
    _fields_ = [("flags", wt.DWORD), ("type", wt.DWORD), ("target", wt.LPWSTR),
                ("comment", wt.LPWSTR), ("written", wt.FILETIME), ("size", wt.DWORD),
                ("blob", ctypes.c_void_p), ("persist", wt.DWORD), ("count", wt.DWORD),
                ("attrs", ctypes.c_void_p), ("alias", wt.LPWSTR), ("username", wt.LPWSTR)]


class MissingCredential(ValueError):
    pass


def credential(provider, secret=None, *, reuse_console=False):
    if provider not in ENDPOINTS:
        raise ValueError("未知 API 服务")
    api = ctypes.WinDLL("advapi32", use_last_error=True)
    target = "AI Classroom Companion" if provider == "OpenAI" else "AI Classroom Companion/"+provider
    if secret is not None:
        secret = secret.strip()
        if not secret or len(secret.encode("utf-16le")) > 2560:
            raise ValueError("API Key 长度无效")
        raw = ctypes.create_string_buffer(secret.encode("utf-16le"))
        c = Credential(type=1,target=target,size=len(raw)-1,blob=ctypes.cast(raw,ctypes.c_void_p),
                       persist=2,username=provider)
        if not api.CredWriteW(ctypes.byref(c),0):
            raise ctypes.WinError(ctypes.get_last_error())
        return True
    ptr = ctypes.POINTER(Credential)()
    if not api.CredReadW(ctypes.c_wchar_p(target),1,0,ctypes.byref(ptr)):
        if ctypes.get_last_error()==1168:
            if provider == "OpenCode Go" and reuse_console:
                return credential("OpenCode")
            raise MissingCredential(f"请先在设置中保存 {provider} API Key")
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        return ctypes.string_at(ptr.contents.blob,ptr.contents.size).decode("utf-16le")
    finally:
        api.CredFree(ptr)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


# Failures raised before any HTTP byte is written. urllib merges a slow connect
# with a slow status line, so a timeout is deliberately absent: it goes to
# ambiguous, where the cost of being wrong is one extra user confirmation rather
# than a second bill.
NEVER_SENT = (socket.gaierror, ConnectionRefusedError, ssl.SSLError, ssl.CertificateError)


def _never_sent(reason):
    return isinstance(reason, NEVER_SENT)


def key_status(provider):
    try:
        credential(provider)
        return "saved"
    except MissingCredential:
        if provider == "OpenCode Go" and key_status("OpenCode") == "saved":
            return "legacy"
        return "missing"


def send(provider, url, key, body=None, session=None, *, extra_headers=None, timeout=None):
    headers = {"Authorization":"Bearer "+key, "Content-Type":"application/json",
               "User-Agent":"AI-Classroom-Companion/0.9.2"}
    if provider == "OpenCode Go":
        headers["x-opencode-session"] = session or uuid.uuid4().hex
    if extra_headers:
        headers.update(extra_headers)
    request = urllib.request.Request(url, None if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode()), headers)
    try:
        with urllib.request.build_opener(NoRedirect()).open(request,timeout=timeout or (45 if body is None else 300)) as response:
            try:
                return json.load(response)
            except (TimeoutError, OSError):
                raise CloudFailure(f"{provider} 响应读取中断 · 结果未知，可能已计费", RESPONSE_PARTIAL) from None
            except ValueError:
                raise CloudFailure(f"{provider} 返回内容无法解析 · 已产生费用", RESPONSE_COMPLETE) from None
    except urllib.error.HTTPError as exc:
        hints = {401:"检查 API Key", 402:"检查账户余额", 403:"检查订阅、工作区区域设置及模型权限",
                 404:"检查模型 ID 和 API 协议", 429:"检查订阅额度或稍后重试",
                 400:"检查模型 ID、视觉输入及 JSON 输出支持"}
        # A 5xx may arrive after the provider already inferred; only a refusal
        # carries proof that nothing was processed.
        phase = AMBIGUOUS if exc.code >= 500 else RESPONSE
        raise CloudFailure(f"{provider} HTTP {exc.code} · {hints.get(exc.code,'检查服务状态和模型配置')}",
                           phase, exc.code) from None
    except urllib.error.URLError as exc:
        if isinstance(exc.reason, TimeoutError):
            raise CloudFailure(f"{provider} 请求超时 · 结果未知，可能已计费", AMBIGUOUS) from None
        if _never_sent(exc.reason):
            raise CloudFailure(f"{provider} 连接失败 · 检查网络后重试", PRE_SEND) from None
        raise CloudFailure(f"{provider} 连接中断 · 结果未知，可能已计费", AMBIGUOUS) from None



class DataBlob(ctypes.Structure):
    _fields_ = [("size", wt.DWORD), ("data", ctypes.c_void_p)]


def _protect_key(value, *, decrypt=False):
    buffer = ctypes.create_string_buffer(value)
    source = DataBlob(len(value), ctypes.cast(buffer, ctypes.c_void_p))
    target = DataBlob()
    api = ctypes.WinDLL("crypt32", use_last_error=True)
    operation = api.CryptUnprotectData if decrypt else api.CryptProtectData
    try:
        # User-bound DPAPI with UI disabled. Do not create a parallel application key.
        if not operation(ctypes.byref(source), None, None, None, None, 1, ctypes.byref(target)):
            raise ValueError("无法访问本机加密凭据，请在当前 Windows 账户重新保存百炼 Key")
        return ctypes.string_at(target.data, target.size)
    finally:
        ctypes.memset(buffer, 0, len(buffer))
        if target.data:
            ctypes.memset(target.data, 0, target.size)
            ctypes.WinDLL("kernel32").LocalFree(ctypes.c_void_p(target.data))


def dashscope_key(path, secret=None):
    path = Path(path)
    if secret is None:
        try:
            blob = path.read_bytes()
        except FileNotFoundError:
            raise MissingCredential("请先在设置中保存所选地域的百炼 API Key") from None
        return _protect_key(blob, decrypt=True).decode("utf-8")

    if not isinstance(secret, str) or not re.fullmatch(r"[!-~]{1,512}", secret.strip()):
        raise ValueError("百炼 API Key 格式无效")
    _save_protected(path, secret.strip().encode("utf-8"))
    return "saved"


def _save_protected(path, value):
    blob = _protect_key(value)
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as staged:
        temporary = Path(staged.name)
    try:
        temporary.write_bytes(blob)
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


DASHSCOPE_SAMPLE = "https://g-adoc.alcasset.com/media/maas_docs/sfm-cn/en/audios/6a4b3c2d1e0f9092.wav"
DASHSCOPE_MODELS = {
    "cn-beijing": {"paraformer-v2", "qwen-audio-3.1-asr-flash-filetrans"},
    "ap-southeast-1": {"qwen-audio-3.1-asr-flash-filetrans"},
}


def dashscope_sample(key_path, region, workspace, model, task_id=None, *, key=None):
    if not isinstance(region, str) or region not in DASHSCOPE_MODELS:
        raise ValueError("请选择百炼工作空间的地域")
    if not isinstance(workspace, str) or not re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", workspace):
        raise ValueError("请输入业务空间 ID，例如 llm-xxx")
    if not isinstance(model, str) or model not in DASHSCOPE_MODELS[region]:
        raise ValueError("所选地域不提供此测试模型")
    if task_id is not None and not (
        isinstance(task_id, str) and re.fullmatch(r"[a-zA-Z0-9_-]{1,80}", task_id)
    ):
        raise ValueError("无效的百炼任务 ID")

    base = f"https://{workspace}.{region}.maas.aliyuncs.com/api/v1"
    if key is None:
        key = dashscope_key(key_path)
    if task_id is None:
        reply = send("DashScope", base + "/services/audio/asr/transcription", key, {
            "model": model, "input": {"file_urls": [DASHSCOPE_SAMPLE]}, "parameters": {},
        }, extra_headers={"X-DashScope-Async": "enable"}, timeout=25)
        submitted = reply.get("output", {}).get("task_id")
        if not isinstance(submitted, str) or not re.fullmatch(r"[a-zA-Z0-9_-]{1,80}", submitted):
            raise CloudFailure("百炼未返回任务 ID，提交状态未知，请先在控制台核对用量", AMBIGUOUS)
        return {"status": "PENDING", "taskId": submitted}

    reply = send("DashScope", base + "/tasks/" + task_id, key, timeout=15)
    output = reply.get("output", {})
    status = output.get("task_status")
    if status in ("PENDING", "RUNNING"):
        return {"status": status, "taskId": task_id}
    if status != "SUCCEEDED":
        code = output.get("code", reply.get("code"))
        safe_code = f"（{code}）" if isinstance(code, str) and re.fullmatch(r"[a-zA-Z0-9_-]{1,64}", code) else ""
        raise ValueError("百炼任务未成功完成或已过期" + safe_code)

    results = output.get("results", [])
    result = results[0] if results else {}
    target = urlsplit(result.get("transcription_url") or "")
    if (
        result.get("subtask_status") != "SUCCEEDED"
        or target.scheme != "https"
        or target.username is not None
        or not (target.hostname or "").endswith((".aliyuncs.com", ".alcasset.com"))
    ):
        raise ValueError("百炼未返回有效的样音转写下载链接")

    # The signed result link is fetched without the API key.
    try:
        with urllib.request.build_opener(NoRedirect()).open(target.geturl(), timeout=15) as response:
            transcript = json.loads(response.read(256_001))
    except (OSError, ValueError):
        raise ValueError("样音已转写，但结果暂时无法下载。可再次查询本次任务。") from None
    text = "\n".join(
        track["text"] for track in transcript.get("transcripts", [])
        if isinstance(track, dict) and isinstance(track.get("text"), str)
    ).strip()
    if not text:
        raise ValueError("百炼未返回有效的样音文本")
    usage = reply.get("usage") or {}
    return {
        "status": "SUCCEEDED", "taskId": task_id, "text": text[:4000],
        "usage": {k: usage[k] for k in ("duration", "total_tokens") if type(usage.get(k)) is int},
    }



SPEECH_UPLOADS = {
    "Groq": ("https://api.groq.com/openai/v1/audio/transcriptions",
             ("whisper-large-v3-turbo", "whisper-large-v3")),
    "OpenAI": ("https://api.openai.com/v1/audio/transcriptions", ("gpt-transcribe",)),
    "DeepSeek": ("https://api.deepseek.com/v1/tools/asr", ("deepseek-asr",)),
}


def mask_key(key):
    if len(key) <= 12:
        return "*" * len(key)
    return key[:8] + "*" * min(len(key) - 10, 18) + key[-2:]


def _speech_config(provider, region, workspace):
    if provider == "DashScope":
        if region not in DASHSCOPE_MODELS:
            raise ValueError("请选择百炼地域")
        if not isinstance(workspace, str) or not re.fullmatch(r"[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?", workspace):
            raise ValueError("请输入业务空间 ID")
        return {"region": region, "workspace": workspace}
    if provider not in SPEECH_UPLOADS:
        raise ValueError("未知语音服务商")
    return {}


def speech_connection(root, request):
    root = Path(root)
    action = request["action"]
    if action == "list":
        entries = []
        for region in DASHSCOPE_MODELS:
            try:
                secret = dashscope_key(root / f"dashscope-{region}.dpapi")
            except (OSError, ValueError):
                continue
            entries.append({"id": f"legacy-{region}", "provider": "DashScope",
                            "label": "原有百炼连接", "region": region, "maskedKey": mask_key(secret)})
        for path in sorted(root.glob("speech-*.dpapi")):
            try:
                profile = json.loads(_protect_key(path.read_bytes(), decrypt=True))
                entries.append(_public_connection(path.stem[7:], profile))
            except (OSError, ValueError, KeyError, TypeError):
                continue
        return entries

    if action == "add":
        key = request.get("key", "").strip()
        label = request.get("label", "").strip()
        provider = request.get("provider")
        config = _speech_config(provider, request.get("region"), request.get("workspace"))
        if not re.fullmatch(r"[!-~]{1,512}", key) or not (0 < len(label) <= 80):
            raise ValueError("请填写连接名称和有效的 API Key")
        profile = {"key": key, "label": label, "provider": provider, **config}
        identifier = uuid.uuid4().hex
        _save_protected(root / f"speech-{identifier}.dpapi", json.dumps(profile).encode())
        return _public_connection(identifier, profile)

    if action != "sample":
        raise ValueError("未知语音 API 操作")
    identifier = request.get("id") or ""
    model = request.get("model")
    task_id = request.get("taskId")
    if identifier in (f"legacy-{region}" for region in DASHSCOPE_MODELS):
        region = identifier.removeprefix("legacy-")
        return dashscope_sample(root / f"dashscope-{region}.dpapi", region, request.get("workspace"), model, task_id)
    if not re.fullmatch(r"[0-9a-f]{32}", identifier):
        raise ValueError("请选择已保存的 API 连接")
    profile = json.loads(_protect_key((root / f"speech-{identifier}.dpapi").read_bytes(), decrypt=True))
    provider = profile["provider"]
    if provider == "DashScope":
        return dashscope_sample(None, profile["region"], profile["workspace"], model, task_id, key=profile["key"])
    if task_id is not None:
        raise ValueError("该服务商使用同步转写")
    return _upload_speech_sample(provider, model, profile["key"])


def _public_connection(identifier, profile):
    return {
        "id": identifier, "provider": profile["provider"], "label": profile["label"],
        "region": profile.get("region"), "workspace": profile.get("workspace"),
        "maskedKey": mask_key(profile["key"]),
    }


def _upload_speech_sample(provider, model, key):
    endpoint, models = SPEECH_UPLOADS[provider]
    if model not in models:
        raise ValueError("请选择此服务商支持的语音模型")
    try:
        with urllib.request.build_opener(NoRedirect()).open(DASHSCOPE_SAMPLE, timeout=15) as response:
            audio = response.read(1_000_001)
    except OSError:
        raise CloudFailure("无法下载公开样音，未提交转写任务", PRE_SEND) from None
    if len(audio) > 1_000_000 or not audio.startswith(b"RIFF") or audio[8:12] != b"WAVE":
        raise ValueError("公开样音格式或大小无效")
    boundary = uuid.uuid4().hex
    fields = b""
    if provider != "DeepSeek":
        fields = (f'--{boundary}\r\nContent-Disposition: form-data; name="model"\r\n\r\n{model}\r\n').encode()
    body = fields + (
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="sample.wav"\r\n'
        'Content-Type: audio/wav\r\n\r\n'
    ).encode() + audio + f"\r\n--{boundary}--\r\n".encode()
    reply = send(provider, endpoint, key, body, timeout=30,
                 extra_headers={"Content-Type": f"multipart/form-data; boundary={boundary}"})
    text = reply.get("text")
    if not isinstance(text, str) or not text.strip():
        raise CloudFailure("服务商未返回有效的样音文本", RESPONSE_COMPLETE)
    usage = reply.get("usage") or {}
    return {"status": "SUCCEEDED", "text": text[:4000],
            "usage": {"total_tokens": usage.get("total_tokens"), "duration_ms": reply.get("duration_ms")}}


def go_usage(reuse_console=False):
    key = _credential_for("OpenCode Go", reuse_console)
    data = send("OpenCode Go", "https://opencode.ai/inference/go/v1/usage", key)
    return {name:value for name,value in data["usage"].items() if name in {"rolling","weekly","monthly"}}


def _credential_for(provider, reuse_console=False):
    """Read a stored key, reporting a local failure as one that never sent."""
    try:
        return credential(provider, reuse_console=reuse_console)
    except (ValueError, OSError) as exc:
        raise CloudFailure(str(exc), PRE_SEND) from None


def complete(config,prompt,image=None,structured=False):
    provider,model=config["provider"],config["model"].strip()
    if provider not in ENDPOINTS or not model:
        raise CloudFailure("请选择服务商并填写模型 ID", PRE_SEND)
    url=ENDPOINTS[provider]
    protocol = "chat-completions" if provider == "DeepSeek" else "responses"
    if provider == "OpenCode Go":
        model = model.removeprefix("opencode-go/")
        protocol = config.get("protocol") or ("responses" if model.startswith("gpt-") else "chat-completions")
        paths = {"responses":"/responses","chat-completions":"/chat/completions"}
        if protocol not in paths or not model:
            raise CloudFailure("OpenCode Go 模型 ID 或协议无效", PRE_SEND)
        url += paths[protocol]
    uri=None
    if image:
        mime="image/png" if image.startswith(bytes.fromhex("89504e47")) else "image/jpeg"
        uri="data:"+mime+";base64,"+base64.b64encode(image).decode("ascii")
    if protocol=="chat-completions":
        content=prompt if not uri else [{"type":"text","text":prompt},{"type":"image_url","image_url":{"url":uri}}]
        body={"model":model,"messages":[{"role":"user","content":content}]}
        if structured:
            body["response_format"]={"type":"json_object"}
    else:
        content=[{"type":"input_text","text":prompt}]
        if uri:
            content.append({"type":"input_image","image_url":uri})
        body={"model":model,"input":[{"role":"user","content":content}],"store":False}
        if structured:
            body["text"]={"format":{"type":"json_object"}}
    if provider == "OpenCode Go":
        key = _credential_for(provider, config.get("reuse_console") is True)
    else:
        key = _credential_for(provider)
    data = send(provider,url,key,body,config.get("session"))
    if protocol=="chat-completions":
        answer=data["choices"][0]["message"]["content"]
    else:
        answer="\n".join(part["text"] for item in data.get("output",[]) for part in item.get("content",[]) if part["type"]=="output_text")
    if not answer:
        # HTTP 200 already happened: the provider finished and would have billed.
        raise CloudFailure(f"{provider} 未返回有效文本", RESPONSE_COMPLETE)
    return {"answer":json.loads(answer) if structured else answer,"model":data.get("model",model),"usage":data.get("usage",{})}
