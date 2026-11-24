"""Cloud LLM adapters using the Windows credential store and standard library."""
import base64
import ctypes
from ctypes import wintypes as wt
import json
import uuid
import urllib.error
import urllib.request

ENDPOINTS = {
    "DeepSeek": "https://api.deepseek.com/chat/completions",
    "OpenCode": "https://opencode.ai/inference/openai/v1/responses",
    "OpenCode Go": "https://opencode.ai/inference/go/openai/v1",
    "OpenAI": "https://api.openai.com/v1/responses",
}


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
            return json.load(response)
    except urllib.error.HTTPError as exc:
        hints = {401:"检查 API Key", 402:"检查账户余额", 403:"检查订阅、工作区区域设置及模型权限",
                 404:"检查模型 ID 和 API 协议", 429:"检查订阅额度或稍后重试",
                 400:"检查模型 ID、视觉输入及 JSON 输出支持"}
        raise RuntimeError(f"{provider} HTTP {exc.code} · {hints.get(exc.code,'检查服务状态和模型配置')}") from None
    except urllib.error.URLError:
        raise RuntimeError(f"{provider} 连接失败 · 检查网络后重试") from None


def go_usage(reuse_console=False):
    key = credential("OpenCode Go", reuse_console=reuse_console)
    data = send("OpenCode Go", "https://opencode.ai/inference/go/v1/usage", key)
    return {name:value for name,value in data["usage"].items() if name in {"rolling","weekly","monthly"}}


def complete(config,prompt,image=None,structured=False):
    provider,model=config["provider"],config["model"].strip()
    if provider not in ENDPOINTS or not model:
        raise ValueError("请选择服务商并填写模型 ID")
    url=ENDPOINTS[provider]
    protocol = "chat-completions" if provider == "DeepSeek" else "responses"
    if provider == "OpenCode Go":
        model = model.removeprefix("opencode-go/")
        protocol = config.get("protocol") or ("responses" if model.startswith("gpt-") else "chat-completions")
        paths = {"responses":"/responses","chat-completions":"/chat/completions"}
        if protocol not in paths or not model:
            raise ValueError("OpenCode Go 模型 ID 或协议无效")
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
        key = credential(provider, reuse_console=config.get("reuse_console") is True)
    else:
        key = credential(provider)
    data = send(provider,url,key,body,config.get("session"))
    if protocol=="chat-completions":
        answer=data["choices"][0]["message"]["content"]
    else:
        answer="\n".join(part["text"] for item in data.get("output",[]) for part in item.get("content",[]) if part["type"]=="output_text")
    if not answer:
        raise ValueError(f"{provider} 未返回有效文本")
    return {"answer":json.loads(answer) if structured else answer,"model":data.get("model",model),"usage":data.get("usage",{})}
