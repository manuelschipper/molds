"""Derive disposable internal molds authorities from one app URL."""

import hashlib
import hmac
from urllib.parse import quote, unquote, urlsplit, urlunsplit


def runtime_environment(database_url):
    parsed = urlsplit(database_url)
    username = unquote(parsed.username or "")
    prefix = "molds_"
    suffix = "_app"
    if not username.startswith(prefix) or not username.endswith(suffix):
        raise ValueError("MOLDS_DATABASE_URL does not contain a managed app role")
    installation_id = username[len(prefix):-len(suffix)]
    app_password = unquote(parsed.password or "")
    return {
        "MOLDS_DATABASE_URL": database_url,
        "MOLDS_EXT_URL": role_url(
            database_url,
            installation_id,
            "ext",
            derive_password(installation_id, app_password, "ext"),
        ),
        "MOLDS_RO_URL": role_url(
            database_url,
            installation_id,
            "ro",
            derive_password(installation_id, app_password, "ro"),
        ),
        "MOLDS_INSTALLATION_ID": installation_id,
    }


def derive_password(installation_id, app_password, role):
    label = f"molds/v1/role-password/{installation_id}/{role}".encode()
    return hmac.new(app_password.encode(), label, hashlib.sha256).hexdigest()


def role_url(base_url, installation_id, role, password):
    parsed = urlsplit(base_url)
    host = parsed.hostname or ""
    if ":" in host:
        host = f"[{host}]"
    if parsed.port is not None:
        host = f"{host}:{parsed.port}"
    username = quote(f"molds_{installation_id}_{role}", safe="")
    password = quote(password, safe="")
    return urlunsplit(
        (parsed.scheme, f"{username}:{password}@{host}", parsed.path, parsed.query, "")
    )
