"""Cloud LLM adapters using the Windows credential store and standard library."""
import base64
import ctypes
from ctypes import wintypes as wt
import json
import socket
import ssl
import uuid
import urllib.error
import urllib.request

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


def send(provider, url, key, body=None, session=None):
    headers = {"Authorization":"Bearer "+key, "Content-Type":"application/json",
               "User-Agent":"AI-Classroom-Companion/0.9.2"}
    if provider == "OpenCode Go":
        headers["x-opencode-session"] = session or uuid.uuid4().hex
    request = urllib.request.Request(url, None if body is None else json.dumps(body).encode(), headers)
    try:
        with urllib.request.build_opener(NoRedirect()).open(request,timeout=45 if body is None else 300) as response:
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
