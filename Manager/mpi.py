#!/usr/bin/env python3
"""ManagePylai 迁移包（``*.mpi.zip``）：整机迁出与迁入。

迁出把「数据库快照 + 配置与证书 + 数据卷密钥 + 运维状态 +（可选）日志」打成
自描述（Manifest / Info）、自校验（Hashes）、密码加密的迁移包；迁入在安装向导
里选择「迁入安装」，依次解密 → 校验 → 落盘配置 → 预灌密钥 → 启动 → 灌库 →
健康检查。

加密：每个条目单独用 ``openssl enc -aes-256-cbc -pbkdf2 -iter 310000 -md sha256``
加密，密码只经 stdin 传递，不出现在 argv / 进程列表。不引入第三方密码库——
zipapp 无法携带 ``cryptography`` 这类 C 扩展，而 openssl 是本工具既有依赖
（生成 PFX 已强制要求）。

Fail Closed：先解密 ``Hashes.json`` 并逐条目校验，全部通过后才写入目标位置；
任一条目缺失或不匹配一律中止，绝不部分导入。
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import secrets
import shutil
import signal
import ssl
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
import zipfile

from contextlib import suppress
from dataclasses import dataclass, field
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

from core import (
    CONFIG_DIR,
    CONFIG_FILE,
    HOME,
    OVERRIDE_FILE,
    PYLAI_CONFIG_ARG,
    STATE_FILE,
    AppContext,
    ComposeConfig,
    DockerCompose,
    InstallAnswers,
    Json,
    ManageError,
    PylaiConfig,
    TomlText,
    WEAK_SECRETS,
    __version__,
    ask,
    ask_bool,
    atomic_write,
    choose,
    confirm_danger,
    ensure_home,
    host_arch,
    nested_get,
    out,
    run,
    toml_list,
    toml_str,
    utc_now_iso,
    verify_public_entry,
)

# ============================================================================
# 常量
# ============================================================================
MPI_DIR = HOME / "mpi"
MPI_SUFFIX = ".mpi.zip"
MPI_FORMAT = "mpi"
MPI_FORMAT_VERSION = 1
MPI_KDF_ITERATIONS = 310_000
MPI_CIPHER_LABEL = "AES-256-CBC"

# 解密后必须完全等于该串，用于判定「密码正确」——不能靠 hash 结果区分密码错误与包损坏
MPI_CHECK_PLAINTEXT = b"PYLAI-MPI-CHECK-V1"

MPI_SERVE_STATE = MPI_DIR / "serve.json"
MPI_ATTEMPTS_FILE = MPI_DIR / "attempts.json"
MPI_MAX_FAILURES = 5
MPI_COOLDOWN_SECONDS = 300

MPI_LOG_TAIL = 5000
MPI_CRYPT_TIMEOUT = 3600
MPI_SERVE_RATE_LIMIT = 30
MPI_SERVE_CHUNK = 1024 * 1024

MPI_INCLUDES_BASE = ("Database", "Config", "DataKeys", "State")


# ============================================================================
# 基础工具
# ============================================================================
def _now_local() -> datetime:
    return datetime.now().astimezone()


def _iso_now() -> str:
    return _now_local().isoformat(timespec="seconds")


def _stamp() -> str:
    return _now_local().strftime("%Y%m%d-%H%M%S")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(MPI_SERVE_CHUNK):
            digest.update(chunk)
    return digest.hexdigest()


def _human_size(size: int) -> str:
    value = float(size)
    for unit in ("B", "KB", "MB", "GB"):
        if value < 1024 or unit == "GB":
            return f"{value:.0f} {unit}" if unit == "B" else f"{value:.1f} {unit}"
        value /= 1024
    return f"{value:.1f} GB"


def _last_json(text: str) -> Json:
    """取输出中最后一行 JSON 对象（CLI 输出可能混入日志行）。"""
    for line in reversed((text or "").strip().splitlines()):
        item = line.strip()
        if not item.startswith("{"):
            continue
        with suppress(json.JSONDecodeError):
            data = json.loads(item)
            if isinstance(data, dict):
                return data
    return {}


def _safe_relpath(name: str) -> Path:
    """迁移包内条目名必须是相对路径（防 zip slip）。"""
    rel = Path(name)
    if not rel.parts or rel.is_absolute() or ".." in rel.parts:
        raise ManageError(f"迁移包条目路径非法: {name}")
    return rel


def _require_openssl() -> None:
    if shutil.which("openssl") is None:
        raise ManageError("未找到 openssl：迁移包加解密依赖它，请先安装 openssl。")


def _project_volume(docker: DockerCompose, logical: str) -> str:
    """解析 compose 逻辑卷名对应的真实卷名（默认带项目名前缀）。"""
    result = docker.compose("config", "--format", "json", check=False, timeout=120)
    if result.returncode == 0 and result.stdout.strip():
        with suppress(json.JSONDecodeError):
            data = json.loads(result.stdout)
            name = str(nested_get(data, f"volumes.{logical}.name", "") or "").strip()
            if name:
                return name
    return f"{docker.project}_{logical}"


def _version_key(version: str) -> tuple[int, ...]:
    parts: list[int] = []
    for piece in str(version).split("."):
        digits = "".join(c for c in piece if c.isdigit())
        parts.append(int(digits) if digits else 0)
    return tuple(parts)


def _postgres_major() -> int:
    """从 compose 文件解析 PostgreSQL 大版本（迁入时用于提示）。"""
    path = ComposeConfig.COMPOSE_FILE
    if not path.is_file():
        return 0
    text = path.read_text(encoding="utf-8", errors="replace")
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped.startswith("image:"):
            continue
        tag = stripped.split(":", 1)[-1].strip().strip('"')
        if tag.startswith("postgres:"):
            major = tag.split(":", 1)[1].split(".")[0].split("-")[0]
            if major.isdigit():
                return int(major)
    return 0


def _load_json(path: Path, label: str) -> Json:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ManageError(f"迁移包内 {label} 无法解析: {exc}") from exc
    if not isinstance(data, dict):
        raise ManageError(f"迁移包内 {label} 结构非法。")
    return data


def _load_optional_json(path: Path) -> Json:
    with suppress(OSError, json.JSONDecodeError):
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return data
    return {}


def _is_secret(rel: Path) -> bool:
    name = rel.name.lower()
    return (
        "certs" in rel.parts
        or name == "pylai.toml"
        or name == "signing-kek"
        or name.endswith((".pfx", ".pem", ".key"))
    )


def _url_host(url: str) -> str:
    return urlparse(url).hostname or "localhost"


# ============================================================================
# 密码策略与失败冷却
# ============================================================================
def validate_mpi_password(password: str, *, origin: str = "") -> list[str]:
    """迁移包密码策略：长度 + 字符类别 + 弱口令/地址复用检查。"""
    errors: list[str] = []

    if len(password) < 12:
        errors.append("长度至少 12 位")
    classes = sum(
        (
            any(c.islower() for c in password),
            any(c.isupper() for c in password),
            any(c.isdigit() for c in password),
            any(not c.isalnum() for c in password),
        )
    )
    if classes < 3:
        errors.append("至少覆盖小写字母、大写字母、数字、符号中的 3 类")
    if is_weak_secret(password):
        errors.append("不能包含常见弱口令片段")
    if origin and password.lower() in origin.lower():
        errors.append("不能与站点地址相同")

    return errors


def is_weak_secret(password: str) -> bool:
    """命中 WEAK_SECRETS（整串或紧凑化后包含）：拦截 Pylai@123456 这类伪强口令。"""
    lowered = password.strip().lower()
    if lowered in WEAK_SECRETS:
        return True
    compact = "".join(c for c in lowered if c.isalnum())
    return any(word in compact for word in WEAK_SECRETS if len(word) >= 6)


def ask_mpi_password(*, confirm: bool = True, origin: str = "") -> str:
    """读取并校验迁移包密码；confirm=True 时二次确认（均不回显）。"""
    while True:
        password = ask("迁移包密码（≥12 位，至少 3 类字符）", secret=True)
        if errors := validate_mpi_password(password, origin=origin):
            out(f"! 密码不符合要求：{'；'.join(errors)}。")
            continue
        if not confirm:
            return password
        if ask("再次输入确认", secret=True) != password:
            out("! 两次输入不一致，请重新设置。")
            continue
        return password


def _attempts() -> Json:
    with suppress(OSError, json.JSONDecodeError):
        data = json.loads(MPI_ATTEMPTS_FILE.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return data
    return {}


def cooldown_remaining() -> int:
    """剩余冷却秒数（连续失败 5 次后冷却 5 分钟）。"""
    return max(0, int(float(_attempts().get("until") or 0) - time.time()))


def failure_count() -> int:
    return int(_attempts().get("count") or 0)


def note_failure() -> None:
    count = failure_count() + 1
    payload: Json = (
        {"count": 0, "until": time.time() + MPI_COOLDOWN_SECONDS}
        if count >= MPI_MAX_FAILURES
        else {"count": count}
    )

    ensure_home()
    MPI_DIR.mkdir(parents=True, exist_ok=True)
    MPI_ATTEMPTS_FILE.write_text(json.dumps(payload) + "\n", encoding="utf-8")
    MPI_ATTEMPTS_FILE.chmod(0o600)


def reset_failures() -> None:
    MPI_ATTEMPTS_FILE.unlink(missing_ok=True)


# ============================================================================
# 加解密
# ============================================================================
def _openssl(src: Path, dst: Path, password: str, *, decrypt: bool) -> None:
    cmd = ["openssl", "enc"]
    if decrypt:
        cmd.append("-d")
    cmd += [
        "-aes-256-cbc",
        "-pbkdf2",
        "-iter",
        str(MPI_KDF_ITERATIONS),
        "-md",
        "sha256",
        "-pass",
        "stdin",
        "-in",
        str(src),
        "-out",
        str(dst),
    ]

    result = run(cmd, check=False, stdin=f"{password}\n", timeout=MPI_CRYPT_TIMEOUT)
    if result.returncode != 0:
        dst.unlink(missing_ok=True)
        detail = (result.stderr or result.stdout).strip()[:300]
        action = "解密" if decrypt else "加密"
        raise ManageError(f"{action}失败（{src.name}）：{detail or 'openssl 返回非零退出码'}")

    if dst.is_file():
        dst.chmod(0o600)


def _encrypt(src: Path, dst: Path, password: str) -> None:
    _openssl(src, dst, password, decrypt=False)


def _decrypt(src: Path, dst: Path, password: str) -> None:
    _openssl(src, dst, password, decrypt=True)


# ============================================================================
# 包写入器
# ============================================================================
@dataclass(slots=True)
class PackageWriter:
    """逐条目加密写入包目录，同时记录明文 sha256 供 Hashes.json 使用。"""

    root: Path
    password: str
    hashes: dict[str, str] = field(default_factory=dict)

    def add(self, name: str, data: bytes, *, record: bool = True) -> None:
        rel = _safe_relpath(name)
        self.root.mkdir(parents=True, exist_ok=True)
        staging = self.root / f".{rel.name}.plain"
        staging.write_bytes(data)
        try:
            self.add_path(name, staging, record=record)
        finally:
            staging.unlink(missing_ok=True)

    def add_path(self, name: str, src: Path, *, record: bool = True) -> None:
        rel = _safe_relpath(name)
        target = self.root / f"{rel}.enc"
        target.parent.mkdir(parents=True, exist_ok=True)
        _encrypt(src, target, self.password)
        if record:
            self.hashes[name] = sha256_file(src)


# ============================================================================
# 迁出
# ============================================================================
class MpiExporter:
    """把当前安装打包成迁移包。"""

    def __init__(self, ctx: AppContext) -> None:
        self.ctx = ctx

    # ---- 对外入口 ----
    def export(
        self,
        *,
        output: Path | None = None,
        include_logs: bool = True,
        full_logs: bool = False,
        password: str | None = None,
    ) -> Path:
        ctx = self.ctx
        ctx.require_installed()
        _require_openssl()

        if not ctx.docker.service_running():
            raise ManageError(
                "后端未运行：停机导出会得到不一致的数据库快照。请先执行 start 再迁出。"
            )

        password = password or ask_mpi_password(origin=ctx.state.public_url)

        work = Path(tempfile.mkdtemp(prefix="pylai-mpi-"))
        try:
            plain = work / "plain"
            plain.mkdir()
            writer = PackageWriter(work / "pkg", password)

            out("\n迁出 Pylai")
            self._step(1, 6, "创建数据库快照")
            self._dump_database(plain)

            self._step(2, 6, "收集配置与证书")
            config_files = self._collect_config(plain)

            self._step(3, 6, "收集数据卷密钥")
            data_keys = self._collect_data_keys(plain)

            self._step(4, 6, "收集运维状态")
            state_files = self._collect_state(plain)

            logs: list[str] = []
            if include_logs:
                self._step(5, 6, "收集日志")
                logs = self._collect_logs(plain, full=full_logs)
            else:
                out("  5/6 跳过日志")

            self._step(6, 6, "计算校验并加密打包")
            sealed = self._seal(
                writer,
                plain,
                config=config_files,
                data_keys=data_keys,
                state=state_files,
                logs=logs,
                full_logs=full_logs,
            )
            target = self._place(sealed, output)
        finally:
            shutil.rmtree(work, ignore_errors=True)

        digest = sha256_file(target)
        out("")
        out(f"已导出: {target}（{_human_size(target.stat().st_size)}）")
        out(f"SHA-256: {digest}")
        out("  请记录该指纹，迁入时可二次核对；包内含全部密钥与数据库，请妥善保管。")
        return target

    # ---- 各步骤 ----
    @staticmethod
    def _step(index: int, total: int, label: str) -> None:
        out(f"  {index}/{total} {label} ... ", end="")

    def _dump_database(self, plain: Path) -> Path:
        docker = self.ctx.docker
        name = f"mpi-{_stamp()}"

        result = docker.exec_pylaios(
            "backup", "create", name, "--config", PYLAI_CONFIG_ARG, timeout=1800
        )
        payload = _last_json(result.stdout)
        dump_name = str(payload.get("name") or f"{name}.dump")

        target = plain / "Db" / "pylai.dump"
        target.parent.mkdir(parents=True, exist_ok=True)
        docker.compose(
            "cp",
            f"backend:/var/lib/pylai/backups/{dump_name}",
            target,
            timeout=1800,
        )

        if not target.is_file() or target.stat().st_size == 0:
            raise ManageError("数据库快照导出失败：容器内未生成 dump 文件。")

        # 容器内快照只是中转产物，导出后立刻删除，避免长期占用数据卷
        with suppress(ManageError):
            docker.exec_pylaios(
                "backup", "delete", dump_name, "--config", PYLAI_CONFIG_ARG,
                check=False, timeout=120,
            )
        out("完成")
        return target

    def _collect_config(self, plain: Path) -> list[str]:
        if not CONFIG_FILE.is_file():
            raise ManageError(f"配置文件不存在: {CONFIG_FILE}")

        root = plain / "Config"
        names: list[str] = []
        for path in sorted(CONFIG_DIR.rglob("*")):
            if not path.is_file() or path.is_symlink():
                continue
            rel = path.relative_to(CONFIG_DIR)
            target = root / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)
            names.append(f"Config/{rel.as_posix()}")

        if not names:
            raise ManageError("配置目录为空，无法迁出。")

        out(f"完成（{len(names)} 个文件）")
        return names

    def _collect_data_keys(self, plain: Path) -> list[str]:
        docker = self.ctx.docker
        volume = _project_volume(docker, "pylai_data")
        target = plain / "DataKeys.tar.gz"

        script = (
            "cd /src && tar -czf /out/DataKeys.tar.gz --ignore-failed-read "
            "dataprotection secrets"
        )
        result = docker.docker(
            "run",
            "--rm",
            "--network",
            "none",
            "-v",
            f"{volume}:/src:ro",
            "-v",
            f"{plain}:/out",
            "--entrypoint",
            "sh",
            self.ctx.state.image,
            "-c",
            script,
            check=False,
            timeout=1800,
        )

        if result.returncode != 0 or not target.is_file():
            detail = (result.stderr or result.stdout).strip()[:300]
            raise ManageError(f"收集数据卷密钥失败：{detail or '容器执行失败'}")

        if target.stat().st_size < 1024:
            out("完成（警告：数据卷内未发现 dataprotection/secrets，迁入后需重新登录）")
        else:
            out("完成")
        return ["DataKeys.tar.gz"]

    def _collect_state(self, plain: Path) -> list[str]:
        root = plain / "State"
        root.mkdir(parents=True, exist_ok=True)

        names: list[str] = []
        for path, filename in (
            (STATE_FILE, "state.json"),
            (ComposeConfig.COMPOSE_FILE, "docker-compose.yml"),
            (OVERRIDE_FILE, "docker-compose.override.yml"),
            (self.ctx.manager.path, "ManagerConfig.toml"),
        ):
            if not path.is_file():
                continue
            shutil.copy2(path, root / filename)
            names.append(f"State/{filename}")

        out("完成")
        return names

    def _collect_logs(self, plain: Path, *, full: bool) -> list[str]:
        root = plain / "Logs"
        root.mkdir(parents=True, exist_ok=True)

        if full:
            out("[警告] 打包全部历史日志，体积可能显著增大。")

        names: list[str] = []
        for service, filename in (
            ("backend", "backend.log"),
            ("nginx", "nginx.log"),
            ("postgres", "postgres.log"),
            ("redis", "redis.log"),
        ):
            tail = "all" if full else str(MPI_LOG_TAIL)
            result = self.ctx.docker.compose(
                "logs", "--timestamps", "--tail", tail, service, check=False, timeout=600
            )
            text = (result.stdout or "") + (result.stderr or "")
            target = root / filename
            target.write_text(text, encoding="utf-8", errors="replace")
            names.append(f"Logs/{filename}")

        out(f"完成（{'全部历史' if full else f'各服务最近 {MPI_LOG_TAIL} 行'}）")
        return names

    # ---- 元数据与打包 ----
    def _source_info(self, *, full_logs: bool) -> Json:
        ctx = self.ctx
        schema = ""
        with suppress(ManageError):
            result = ctx.docker.exec_pylaios(
                "db", "status", "--config", PYLAI_CONFIG_ARG, check=False, timeout=120
            )
            applied = _last_json(result.stdout).get("applied") or []
            if applied:
                schema = str(applied[-1])

        return {
            "Hostname": _hostname(),
            "Mode": ctx.state.mode,
            "PylaiVersion": ctx.state.version,
            "ManagerVersion": __version__,
            "DbSchema": schema,
            "PostgresMajor": _postgres_major(),
            "Arch": host_arch(),
            "PublicUrl": ctx.state.public_url,
            "FullLogs": full_logs,
        }

    def _seal(
        self,
        writer: PackageWriter,
        plain: Path,
        *,
        config: list[str],
        data_keys: list[str],
        state: list[str],
        logs: list[str],
        full_logs: bool,
    ) -> Path:
        info: Json = {
            "FormatVersion": MPI_FORMAT_VERSION,
            "CreatedAt": _iso_now(),
            "Source": self._source_info(full_logs=full_logs),
            "Crypto": {
                "Cipher": MPI_CIPHER_LABEL,
                "Kdf": "PBKDF2-SHA256",
                "Iterations": MPI_KDF_ITERATIONS,
            },
            "Contents": {
                "Database": "Db/pylai.dump",
                "Config": "Config/",
                "DataKeys": "DataKeys.tar.gz",
                "State": "State/",
                "Logs": "Logs/" if logs else "",
            },
        }

        for name in ["Db/pylai.dump", *config, *data_keys, *state, *logs]:
            writer.add_path(name, plain / name)

        # Info / Hashes / Verify 不参与自身校验：先固化数据条目的哈希快照
        writer.add(
            "Info.json",
            json.dumps(info, ensure_ascii=False, indent=2).encode("utf-8"),
            record=False,
        )

        files = dict(writer.hashes)
        writer.add(
            "Hashes.json",
            json.dumps(
                {"Algorithm": "sha256", "Files": files}, ensure_ascii=False, indent=2
            ).encode("utf-8"),
            record=False,
        )
        writer.add("Verify.bin", MPI_CHECK_PLAINTEXT, record=False)

        manifest: Json = {
            "Format": MPI_FORMAT,
            "FormatVersion": MPI_FORMAT_VERSION,
            "App": "Pylai",
            "Version": self.ctx.state.version,
            "CreatedAt": info["CreatedAt"],
            "Arch": info["Source"]["Arch"],
            "Encrypted": True,
            "Includes": [*MPI_INCLUDES_BASE, *(["Logs"] if logs else [])],
            "Entries": len(files),
        }
        (writer.root / "Manifest.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
        )

        package = writer.root.parent / f"{_stamp()}{MPI_SUFFIX}"
        with zipfile.ZipFile(package, "w", compression=zipfile.ZIP_STORED) as archive:
            archive.writestr("Manifest.json", (writer.root / "Manifest.json").read_bytes())
            for path in sorted(writer.root.rglob("*.enc")):
                archive.writestr(path.relative_to(writer.root).as_posix(), path.read_bytes())

        package.chmod(0o600)
        out("完成")
        return package

    def _place(self, package: Path, output: Path | None) -> Path:
        if output is None:
            folder = MPI_DIR / secrets.token_hex(4)
            folder.mkdir(parents=True, exist_ok=True)
            target = _unique_path(folder, package.name)
            shutil.move(str(package), target)
        else:
            target = output.expanduser()
            if target.exists():
                raise ManageError(f"目标文件已存在: {target}")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(package, target)

        target.chmod(0o600)
        return target


def _unique_path(folder: Path, name: str) -> Path:
    """同秒冲突时追加 -2、-3…"""
    target = folder / name
    if not target.exists():
        return target
    stem = name.removesuffix(MPI_SUFFIX)
    for index in range(2, 100):
        candidate = folder / f"{stem}-{index}{MPI_SUFFIX}"
        if not candidate.exists():
            return candidate
    raise ManageError(f"{folder} 内同名迁移包过多，请先执行 migrate clean。")


def _hostname() -> str:
    with suppress(OSError):
        return os.uname().nodename
    return "unknown"


# ============================================================================
# 迁入：解密与校验
# ============================================================================
def download_package(url: str, dest: Path, *, sha256_expected: str | None = None) -> str:
    """从 URL 拉取迁移包；自签 https 证书仅警告后继续（内容仍由包内 Hashes 校验）。"""
    out(f"==> 下载迁移包 {url}")
    request = urllib.request.Request(
        url, headers={"User-Agent": f"ManagePylai/{__version__}"}
    )

    def pull(context: ssl.SSLContext | None) -> None:
        with urllib.request.urlopen(request, timeout=300, context=context) as resp:
            with dest.open("wb") as fh:
                shutil.copyfileobj(resp, fh, MPI_SERVE_CHUNK)

    try:
        pull(None)
    except ssl.SSLCertVerificationError:
        out("[警告] 站点证书校验失败（自签证书？），已按不校验证书继续下载。")
        pull(ssl._create_unverified_context())  # noqa: S323 - 显式警告后降级
    except (OSError, urllib.error.URLError) as exc:
        dest.unlink(missing_ok=True)
        raise ManageError(f"下载迁移包失败: {exc}") from exc

    dest.chmod(0o600)
    digest = sha256_file(dest)
    if sha256_expected and digest.lower() != sha256_expected.strip().lower():
        dest.unlink(missing_ok=True)
        raise ManageError(f"迁移包 SHA-256 不匹配：期望 {sha256_expected}，实际 {digest}。")

    out(f"  已下载 {_human_size(dest.stat().st_size)}（SHA-256 {digest[:16]}…）")
    return digest


@dataclass(slots=True)
class SealedPackage:
    """已通过密码校验与完整性校验的迁移包（明文解到临时目录）。"""

    path: Path
    manifest: Json
    info: Json
    hashes: Json
    plain: Path

    def file(self, name: str) -> Path:
        return self.plain / _safe_relpath(name)

    @property
    def source(self) -> Json:
        return self.info.get("Source") or {}


class MpiImporter:
    """把迁移包还原成一台可用实例。"""

    def __init__(self, ctx: AppContext) -> None:
        self.ctx = ctx

    # ---- 包识别（无需密码） ----
    @staticmethod
    def read_manifest(package: Path) -> Json:
        if not package.is_file():
            raise ManageError(f"迁移包不存在: {package}")
        try:
            with zipfile.ZipFile(package) as archive:
                manifest = json.loads(archive.read("Manifest.json").decode("utf-8"))
        except zipfile.BadZipFile as exc:
            raise ManageError(f"不是有效的迁移包（zip 结构损坏）: {package}") from exc
        except (KeyError, UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ManageError("迁移包缺少可识别的 Manifest.json，拒绝导入。") from exc

        if str(manifest.get("Format")) != MPI_FORMAT:
            raise ManageError(f"不是 Pylai 迁移包（Format={manifest.get('Format')!r}）。")
        if int(manifest.get("FormatVersion") or 0) != MPI_FORMAT_VERSION:
            raise ManageError(
                f"迁移包格式版本 {manifest.get('FormatVersion')} 不受支持，请升级 ManagePylai。"
            )
        return manifest

    # ---- 解密 + 完整性校验 ----
    def open(self, package: Path, password: str, workdir: Path) -> SealedPackage:
        _require_openssl()

        if remaining := cooldown_remaining():
            raise ManageError(f"迁移包密码错误次数过多，请 {remaining} 秒后再试。")

        manifest = self.read_manifest(package)
        if not manifest.get("Encrypted"):
            raise ManageError("迁移包未加密（Encrypted=false），拒绝导入。")

        enc = workdir / "enc"
        plain = workdir / "plain"
        enc.mkdir(parents=True, exist_ok=True)
        plain.mkdir(parents=True, exist_ok=True)

        with zipfile.ZipFile(package) as archive:
            names = set(archive.namelist())

            verify = self._decrypt_member(
                archive, "Verify.bin", enc, password, tolerant=True
            )
            if verify is None or verify.read_bytes() != MPI_CHECK_PLAINTEXT:
                note_failure()
                left = max(0, MPI_MAX_FAILURES - failure_count())
                raise ManageError(
                    f"迁移包密码错误（还可尝试 {left} 次，超过将冷却 5 分钟）。"
                )
            reset_failures()

            info_path = self._decrypt_member(archive, "Info.json", enc, password)
            hashes_path = self._decrypt_member(archive, "Hashes.json", enc, password)
            if info_path is None or hashes_path is None:
                raise ManageError("迁移包内 Info/Hashes 解密失败。")
            info = _load_json(info_path, "Info.json")
            hashes = _load_json(hashes_path, "Hashes.json")

            files = hashes.get("Files") or {}
            if not isinstance(files, dict) or not files:
                raise ManageError("Hashes.json 为空，拒绝导入（Fail Closed）。")

            expected = {
                "Manifest.json",
                "Verify.bin.enc",
                "Info.json.enc",
                "Hashes.json.enc",
                *(f"{name}.enc" for name in files),
            }
            if unexpected := sorted(names - expected):
                raise ManageError(f"迁移包含未登记条目 {unexpected}，拒绝导入。")
            if missing := sorted(expected - names):
                raise ManageError(f"迁移包缺少条目 {missing}，拒绝导入。")

            for name, digest in files.items():
                rel = _safe_relpath(str(name))
                encrypted = plain / f"{rel}.enc"
                target = plain / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                try:
                    self._extract(archive, f"{name}.enc", encrypted)
                    _decrypt(encrypted, target, password)
                    actual = sha256_file(target)
                except BaseException:
                    # 任何中途失败都清掉已解出的半成品，绝不留可被误用的数据
                    shutil.rmtree(plain, ignore_errors=True)
                    raise
                finally:
                    encrypted.unlink(missing_ok=True)

                if actual != str(digest).lower():
                    shutil.rmtree(plain, ignore_errors=True)
                    raise ManageError(
                        f"完整性校验失败（{name}）：期望 {digest}，实际 {actual}。"
                        "迁移包可能已损坏或被篡改，拒绝导入（Fail Closed）。"
                    )
            out(f"校验 Hashes.json ... {len(files)}/{len(files)} 通过 ✓")

        return SealedPackage(
            path=package, manifest=manifest, info=info, hashes=hashes, plain=plain
        )

    def _decrypt_member(
        self,
        archive: zipfile.ZipFile,
        name: str,
        enc: Path,
        password: str,
        *,
        tolerant: bool = False,
    ) -> Path | None:
        """tolerant=True 时解密失败返回 None（密码错误要按口令问题报错，而非解密报错）。"""
        cipher = enc / f"{Path(name).name}.enc"
        target = enc / Path(name).name
        self._extract(archive, f"{name}.enc", cipher)
        try:
            _decrypt(cipher, target, password)
        except ManageError:
            if not tolerant:
                raise
            return None
        finally:
            cipher.unlink(missing_ok=True)
        return target

    @staticmethod
    def _extract(archive: zipfile.ZipFile, member: str, dest: Path) -> None:
        dest.parent.mkdir(parents=True, exist_ok=True)
        with archive.open(member) as src, dest.open("wb") as fh:
            shutil.copyfileobj(src, fh, MPI_SERVE_CHUNK)

    # ---- 兼容性 ----
    def check_compatibility(self, sealed: SealedPackage, target_version: str) -> None:
        source = sealed.source
        source_version = str(source.get("PylaiVersion") or sealed.manifest.get("Version") or "")

        out(
            f"读取 Manifest: Pylai v{source_version or '?'} / {sealed.manifest.get('Arch') or '?'}"
            f" / {sealed.manifest.get('CreatedAt') or '?'} 导出 ✓"
        )

        if source_version and target_version:
            if _version_key(target_version) < _version_key(source_version):
                raise ManageError(
                    f"禁止降级迁移：目标版本 v{target_version} 低于迁移包来源 v{source_version}。"
                    "请先安装不低于来源版本的目标实例。"
                )
            out(f"兼容性: 目标 v{target_version} ≥ 源 v{source_version} ✓")

        local_arch = host_arch()
        if str(sealed.manifest.get("Arch") or "").upper() != local_arch:
            out(
                f"[警告] 迁移包架构 {sealed.manifest.get('Arch')} 与本机 {local_arch} 不一致，"
                f"迁入后需重新拉取 {local_arch} 镜像。"
            )

        source_pg = int(source.get("PostgresMajor") or 0)
        target_pg = _postgres_major()
        if source_pg and target_pg and source_pg != target_pg:
            out(
                f"[警告] 来源 PostgreSQL {source_pg} 与目标 {target_pg} 大版本不同："
                "逻辑 dump 不受影响，迁入后请确认 db status 无 pending 迁移。"
            )

    # ---- 主流程 ----
    def restore(
        self,
        package: Path,
        *,
        image: str,
        target_version: str,
        password: str | None = None,
        yes: bool = False,
        force: bool = False,
        public_url: str | None = None,
    ) -> None:
        ctx = self.ctx

        if ctx.state.installed:
            if not force:
                raise ManageError(
                    "目标机器已安装 Pylai：迁入会全量覆盖现有数据。"
                    "请先执行 uninstall，或加 --force 并在交互中确认。"
                )
            if not yes and not confirm_danger("将以迁移包全量覆盖本机现有数据库与配置。"):
                out("已取消。")
                return

        work = Path(tempfile.mkdtemp(prefix="pylai-mpi-in-"))
        try:
            password = password or ask_mpi_password(confirm=False)
            sealed = self.open(package, password, work)
            self.check_compatibility(sealed, target_version)

            out("\nPylai 迁入安装")
            answers, target_url = self._plan(sealed, target_version, public_url, yes=yes)

            if not yes and not ask_bool("确认以该迁移包全量覆盖安装？", True):
                out("已取消。")
                return

            self._apply(
                sealed,
                image=image,
                target_version=target_version,
                answers=answers,
                target_url=target_url,
                source_url=str(sealed.source.get("PublicUrl") or ""),
            )
        finally:
            shutil.rmtree(work, ignore_errors=True)

    # ---- 计划：从包内推导安装答案 ----
    def _plan(
        self,
        sealed: SealedPackage,
        target_version: str,
        public_url: str | None,
        *,
        yes: bool,
    ) -> tuple[InstallAnswers, str]:
        config_text = sealed.file("Config/pylai.toml").read_text(encoding="utf-8")
        try:
            data = tomllib.loads(config_text)
        except tomllib.TOMLDecodeError as exc:
            raise ManageError(f"迁移包内的 pylai.toml 不是合法 TOML: {exc}") from exc

        source_url = str(nested_get(data, "Frontend.Url", "http://localhost:8080"))
        source_state = _load_optional_json(sealed.file("State/state.json"))
        public_port = int(source_state.get("public_port") or 8080)
        api_port = int(source_state.get("api_port") or 5000)

        if public_url:
            chosen_url = public_url
        elif yes:
            chosen_url = source_url
        else:
            chosen_url = ask("新环境公网地址（默认沿用来源）", source_url)

        out(f"  来源版本    v{sealed.source.get('PylaiVersion') or target_version}")
        out(f"  目标版本    v{target_version}")
        out(f"  来源地址    {source_url}")
        out(f"  端口        公开 {public_port} / API {api_port}")
        out(f"  部署到      {chosen_url}")

        answers = self._answers_from_text(config_text, chosen_url, public_port, api_port)
        return answers, chosen_url

    @staticmethod
    def _answers_from_text(
        config_text: str, public_url: str, public_port: int, api_port: int
    ) -> InstallAnswers:
        # 复用 InstallAnswers 的解析路径：先落到临时文件，避免重复实现连接串解析
        work = Path(tempfile.mkdtemp(prefix="pylai-mpi-answers-"))
        try:
            path = work / "pylai.toml"
            path.write_text(config_text, encoding="utf-8")
            answers = PylaiConfig.from_existing(path).extract_answers()
        finally:
            shutil.rmtree(work, ignore_errors=True)

        if not answers.db_password or not answers.redis_password:
            raise ManageError(
                "迁移包内的配置无法提取数据库/Redis 密码（ConnectionString 或 [Redis] 缺失）。"
            )

        answers.public_url = public_url
        answers.public_port = public_port
        answers.api_port = api_port
        return answers

    # ---- 执行 ----
    def _apply(
        self,
        sealed: SealedPackage,
        *,
        image: str,
        target_version: str,
        answers: InstallAnswers,
        target_url: str,
        source_url: str,
    ) -> None:
        ctx = self.ctx
        docker = ctx.docker

        out("\n执行迁入")
        out("  1/8 解密并校验 Hashes.json ... 完成")
        out("  2/8 兼容性检查 ... 完成")

        out("  3/8 落盘配置与证书 ... ", end="")
        self._install_config(sealed)
        out("完成")

        out("  4/8 预灌数据卷密钥 ... ", end="")
        self._install_data_keys(sealed, image)
        out("完成")

        out("  5/8 生成配置并启动服务 ... ", end="")
        self._apply_public_url(target_url)
        ComposeConfig.generate(answers, ctx.manager, image)
        docker.validate_compose()
        docker.compose("up", "-d", "--remove-orphans", timeout=600)
        if not docker.wait_healthy(answers.api_port, timeout=None, warn_after=300):
            docker.dump_diagnostics(tail=200)
            raise ManageError("迁入启动失败：backend 未就绪，请查看上方诊断。")
        out("完成")

        out("  6/8 恢复数据库 ... ", end="")
        self._restore_database(sealed)
        out("完成")

        out("  7/8 核对公网地址")
        self._report_url_change(source_url, target_url)

        out("  8/8 健康检查 ... ")
        self._verify(answers)

        self._save_state(sealed, image, target_version, answers, target_url)

        out("\nPylai 迁入完成")
        out(f"  用户端    {target_url}/")
        out(f"  管理台    {target_url}/admin/")
        out(f"  健康检查  http://127.0.0.1:{answers.api_port}/health/ready")
        out("  账号与密码随数据库一并迁入，可直接使用原凭据登录。")

    @staticmethod
    def _install_config(sealed: SealedPackage) -> None:
        ensure_home()
        root = sealed.plain / "Config"
        if not root.is_dir():
            raise ManageError("迁移包内缺少 Config/ 目录。")

        for path in sorted(root.rglob("*")):
            if not path.is_file():
                continue
            rel = path.relative_to(root)
            target = CONFIG_DIR / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)
            target.chmod(0o600 if _is_secret(rel) else 0o644)

    def _install_data_keys(self, sealed: SealedPackage, image: str) -> None:
        archive = sealed.file("DataKeys.tar.gz")
        if not archive.is_file():
            raise ManageError("迁移包内缺少 DataKeys.tar.gz。")

        docker = self.ctx.docker
        volume = _project_volume(docker, "pylai_data")

        # 必须在 backend 首次启动前灌入：entrypoint 发现 secrets/dp-kek 缺失会生成新
        # KEK，导致迁入的 dataprotection 密钥环无法解密（全部会话失效）。
        script = "tar -xzf /mpi/DataKeys.tar.gz -C /dst && chown -R pylai:pylai /dst"
        result = docker.docker(
            "run",
            "--rm",
            "--network",
            "none",
            "-v",
            f"{volume}:/dst",
            "-v",
            f"{archive.parent}:/mpi:ro",
            "--entrypoint",
            "sh",
            image,
            "-c",
            script,
            check=False,
            timeout=600,
        )
        if result.returncode != 0:
            detail = (result.stderr or result.stdout).strip()[:300]
            raise ManageError(f"写入数据卷密钥失败：{detail or '容器执行失败'}")

    @staticmethod
    def _apply_public_url(target_url: str) -> None:
        """包内配置沿用来源地址，落盘后按目标地址改写（与「修改公开地址」同语义）。"""
        text = CONFIG_FILE.read_text(encoding="utf-8")
        origin = target_url.rstrip("/")
        host = _url_host(target_url)

        allowed_hosts = [host]
        if host not in {"localhost", "127.0.0.1", "::1"}:
            allowed_hosts.extend(("localhost", "127.0.0.1"))

        t = TomlText(text)
        t.set("[Frontend]", "Url", toml_str(target_url))
        t.set("[OpenIddict]", "Issuer", toml_str(origin))
        t.set("[OpenIddict]", "RequireHttps", "true" if origin.startswith("https://") else "false")
        t.set("[Server]", "AllowedHosts", toml_list(allowed_hosts))
        t.set("[Mfa]", "RelyingPartyId", toml_str(host))
        t.set("[Mfa]", "Origins", toml_list([origin]))
        t.set("[Cors]", "AllowedOrigins", toml_list([origin]))
        t.set(
            "[Cookie]",
            "SecurePolicy",
            toml_str("Always" if origin.startswith("https://") else "SameAsRequest"),
        )
        atomic_write(CONFIG_FILE, str(t))

    def _restore_database(self, sealed: SealedPackage) -> None:
        docker = self.ctx.docker
        dump = sealed.file("Db/pylai.dump")
        if not dump.is_file():
            raise ManageError("迁移包内缺少数据库快照 Db/pylai.dump。")

        name = "mpi-restore.dump"
        docker.compose("cp", dump, f"backend:/var/lib/pylai/backups/{name}", timeout=1800)
        docker.exec_pylaios(
            "backup", "restore", name, "--config", PYLAI_CONFIG_ARG, timeout=1800
        )

        # 重启 backend：entrypoint 会按目标版本补齐迁移 / bootstrap / 密钥重加密，
        # 避免快照来自较低版本时留下 pending 迁移（serve 门禁会拒绝启动）。
        docker.compose("restart", "-t", "30", "backend", timeout=300)

        with suppress(ManageError):
            docker.exec_pylaios(
                "backup", "delete", name, "--config", PYLAI_CONFIG_ARG,
                check=False, timeout=120,
            )

    @staticmethod
    def _report_url_change(source_url: str, target_url: str) -> None:
        if source_url.rstrip("/") == target_url.rstrip("/"):
            out("      公网地址未变化，无需额外处理。")
            return

        out(f"      公网地址已变更：{source_url} → {target_url}")
        out("      pylai.toml 的 Issuer / CORS / MFA Origins 已同步更新。")
        out("      [注意] 数据库中已注册 client 的 redirect_uri 无法可靠自动改写，")
        out("             请在管理台逐项核对回调地址，否则第三方登录会失败。")

    def _verify(self, answers: InstallAnswers) -> None:
        docker = self.ctx.docker
        if not docker.wait_healthy(answers.api_port, timeout=None, warn_after=300):
            docker.dump_diagnostics(tail=200)
            raise ManageError("迁入后健康检查未通过，请查看上方诊断信息。")

        if not docker.service_running("nginx"):
            docker.dump_diagnostics(tail=200)
            raise ManageError("迁入后对外入口 Nginx 未运行：站点会返回 502。")

        verify_public_entry(self.ctx, port=answers.public_port)

    def _save_state(
        self,
        sealed: SealedPackage,
        image: str,
        target_version: str,
        answers: InstallAnswers,
        target_url: str,
    ) -> None:
        state = self.ctx.state
        source_state = _load_optional_json(sealed.file("State/state.json"))
        for key in ("max_email", "admin_email"):
            if source_state.get(key):
                state.set(key, source_state[key])

        state.set("version", target_version)
        state.set("architecture", host_arch())
        state.set("image", image)
        state.set("public_url", target_url)
        state.set("public_port", answers.public_port)
        state.set("api_port", answers.api_port)
        state.set("installed_at", utc_now_iso())
        state.set("mode", "compose")
        state.set("migrated_from", str(sealed.source.get("Hostname") or ""))
        state.set("migrated_at", utc_now_iso())
        state.save()


# ============================================================================
# 迁移包清单
# ============================================================================
def list_packages() -> list[Json]:
    if not MPI_DIR.is_dir():
        return []

    entries: list[Json] = []
    paths = sorted(
        MPI_DIR.rglob(f"*{MPI_SUFFIX}"),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )
    for path in paths:
        manifest: Json = {}
        with suppress(ManageError):
            manifest = MpiImporter.read_manifest(path)

        entries.append(
            {
                "path": path,
                "name": path.name,
                "size": path.stat().st_size,
                "created": datetime.fromtimestamp(path.stat().st_mtime).strftime(
                    "%Y-%m-%d %H:%M:%S"
                ),
                "version": manifest.get("Version", "-"),
                "arch": manifest.get("Arch", "-"),
            }
        )
    return entries


def print_packages() -> None:
    entries = list_packages()
    if not entries:
        out(f"迁移包目录为空：{MPI_DIR}")
        return

    out(f"迁移包（{MPI_DIR}）：")
    for index, item in enumerate(entries, 1):
        out(
            f"  [{index}] {item['name']}  v{item['version']} / {item['arch']}"
            f"  {_human_size(item['size'])}  {item['created']}"
        )


def clean_packages() -> None:
    entries = list_packages()
    if not entries:
        out("没有可清理的迁移包。")
        return
    shutil.rmtree(MPI_DIR, ignore_errors=True)
    out(f"已删除 {len(entries)} 个迁移包（{MPI_DIR}）。")


# ============================================================================
# 迁出服务（临时 HTTP 分发）
# ============================================================================
@dataclass(slots=True)
class ServeSession:
    package: Path
    route: str
    user: str
    password: str
    expires_at: float


class MpiServeServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True
    timeout = 5

    def __init__(self, address: tuple[str, int], session: ServeSession) -> None:
        self.session = session
        self.hits: dict[str, list[float]] = {}
        super().__init__(address, MpiServeHandler)


class MpiServeHandler(BaseHTTPRequestHandler):
    server: MpiServeServer  # type: ignore[assignment]
    server_version = "ManagePylai"
    sys_version = ""

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        pass

    def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler 约定
        session = self.server.session
        if time.time() >= session.expires_at:
            self._send_text(410, "迁出服务已过期。")
            return

        if self.path.split("?", 1)[0] != session.route:
            self._send_text(404, "Not Found")
            return

        if not self._allow(self.client_address[0]):
            self._send_text(429, "请求过于频繁，请稍后再试。")
            return

        if not self._authorized(session):
            self._challenge()
            return

        self._send_package(session.package)

    # ---- 内部 ----
    def _allow(self, client: str) -> bool:
        now = time.time()
        hits = [t for t in self.server.hits.get(client, []) if now - t < 60]
        if len(hits) >= MPI_SERVE_RATE_LIMIT:
            self.server.hits[client] = hits
            return False
        hits.append(now)
        self.server.hits[client] = hits
        return True

    def _authorized(self, session: ServeSession) -> bool:
        header = self.headers.get("Authorization", "")
        if not header.startswith("Basic "):
            return False
        with suppress(ValueError, UnicodeDecodeError):
            raw = base64.b64decode(header[6:]).decode("utf-8")
            user, _, password = raw.partition(":")
            return secrets.compare_digest(user, session.user) and secrets.compare_digest(
                password, session.password
            )
        return False

    def _challenge(self) -> None:
        body = b"401 Unauthorized"
        self.send_response(401)
        self.send_header("WWW-Authenticate", 'Basic realm="Pylai migrate"')
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _send_text(self, code: int, text: str) -> None:
        body = text.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _send_package(self, package: Path) -> None:
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(package.stat().st_size))
        self.send_header("Content-Disposition", f'attachment; filename="{package.name}"')
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

        with package.open("rb") as fh:
            while chunk := fh.read(MPI_SERVE_CHUNK):
                self.wfile.write(chunk)


def serve(
    ctx: AppContext,
    *,
    package: Path | None = None,
    bind: str = "127.0.0.1",
    port: int = 0,
    minutes: int = 30,
) -> None:
    """前台提供一次性下载：随机路径 + Basic Auth + 限时 + 限速。"""
    entries = list_packages()
    if package is None:
        if not entries:
            raise ManageError(f"没有可提供的迁移包：{MPI_DIR} 为空，请先执行 migrate export。")
        if len(entries) == 1:
            package = entries[0]["path"]
        else:
            chosen = choose(
                [
                    (f"{e['name']}（v{e['version']}，{_human_size(e['size'])}）", e["path"])
                    for e in entries
                ],
                "请选择要提供的迁移包",
            )
            if chosen is None:
                raise ManageError("未选择迁移包。")
            package = chosen
    else:
        package = package.expanduser()
        if not package.is_file():
            raise ManageError(f"迁移包不存在: {package}")

    route = f"/mpi/{secrets.token_urlsafe(12)}/{package.name}"
    session = ServeSession(
        package=package,
        route=route,
        user=f"pylai-{secrets.token_hex(3)}",
        password=secrets.token_urlsafe(12),
        expires_at=time.time() + max(1, minutes) * 60,
    )

    server = MpiServeServer((bind, port), session)
    actual_port = server.server_address[1]
    expire_at = datetime.fromtimestamp(session.expires_at).strftime("%H:%M:%S")

    _write_serve_state(server, session, actual_port)

    out("\n迁出服务已启动（仅本次有效）")
    if bind in {"0.0.0.0", "::"}:
        out("[警告] 监听所有网卡：迁移包含全部密钥与数据库，请确保网络环境可信。")
        out(f"  地址   http://<本机IP>:{actual_port}{route}")
    else:
        out(f"  地址   http://127.0.0.1:{actual_port}{route}")
        out("  提示   其他机器拉取需改用 --bind 0.0.0.0")
    out(f"  用户名 {session.user}")
    out(f"  密码   {session.password}")
    out(f"  有效期 至 {expire_at}（{minutes} 分钟），Ctrl+C 或 migrate stop 停止")
    out("  在目标机器执行：")
    out(f"    ManagePylai.pyz install --from-mpi-url http://<本机IP>:{actual_port}{route}")

    try:
        while time.time() < session.expires_at:
            server.handle_request()
        out("\n迁出服务已到有效期，自动停止。")
    except KeyboardInterrupt:
        out("\n迁出服务已停止。")
    finally:
        server.server_close()
        MPI_SERVE_STATE.unlink(missing_ok=True)


def _write_serve_state(server: MpiServeServer, session: ServeSession, port: int) -> None:
    ensure_home()
    MPI_DIR.mkdir(parents=True, exist_ok=True)
    MPI_SERVE_STATE.write_text(
        json.dumps(
            {
                "pid": os.getpid(),
                "port": port,
                "route": session.route,
                "package": str(session.package),
                "expires_at": session.expires_at,
            },
            ensure_ascii=False,
        )
        + "\n",
        encoding="utf-8",
    )
    MPI_SERVE_STATE.chmod(0o600)


def stop_serving() -> None:
    try:
        data = json.loads(MPI_SERVE_STATE.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        out("迁出服务未在运行。")
        return

    pid = int(data.get("pid") or 0)
    alive = False
    if pid > 0:
        with suppress(OSError):
            cmdline = Path(f"/proc/{pid}/cmdline").read_bytes()
            alive = b"migrate" in cmdline and b"serve" in cmdline
        if alive:
            with suppress(OSError):
                os.kill(pid, signal.SIGTERM)

    MPI_SERVE_STATE.unlink(missing_ok=True)
    out("迁出服务已停止。" if alive else "迁出服务记录已清理（进程已不存在）。")


def serve_status() -> None:
    try:
        data = json.loads(MPI_SERVE_STATE.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        out("迁出服务未在运行。")
        return

    remaining = int(float(data.get("expires_at") or 0) - time.time())
    if remaining <= 0:
        out("迁出服务记录已过期（可用 migrate stop 清理）。")
        return
    out(f"迁出服务运行中：端口 {data.get('port')}，剩余 {max(0, remaining) // 60} 分钟")
    out(f"  路径 {data.get('route')}")


# ============================================================================
# 菜单入口
# ============================================================================
def export_interactive(ctx: AppContext) -> None:
    """迁出向导：密码 → 日志范围 → 打包 → 可选开放下载。"""
    ctx.require_installed()

    password = ask_mpi_password(origin=ctx.state.public_url)
    include_logs = ask_bool("包含各服务最近 5000 行日志？", True)
    full_logs = ask_bool("改为包含全部历史日志？体积可能显著增大", False) if include_logs else False

    target = MpiExporter(ctx).export(
        include_logs=include_logs, full_logs=full_logs, password=password
    )

    if ask_bool("现在临时开放下载，供其他机器拉取？", True):
        serve(ctx, package=target, minutes=30)
