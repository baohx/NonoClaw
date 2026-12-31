"""Keep references to credentials, never their values, in portable templates."""

import re

REFERENCE = re.compile(r"\$[A-Za-z_][A-Za-z0-9_]*")


def sanitize(value, env, path=""):
    if isinstance(value, list):
        return [sanitize(v, env, f"{path}_{i}") for i, v in enumerate(value)]
    if not isinstance(value, dict):
        return value
    result = {}
    for key, item in value.items():
        field = (path + "_" + key).strip("_")
        normalized = re.sub("[^a-z0-9]", "", key.lower())
        if normalized in {"env", "headers", "extraheaders", "customheaders"}:
            result[key] = {}
        elif normalized.endswith(("apikey", "apisecret", "password", "authorization",
                                  "accesstoken", "authtoken", "refreshtoken", "clientsecret",
                                  "privatekey")) or normalized in {"token", "secret"}:
            if not item or (isinstance(item, str) and REFERENCE.fullmatch(item)):
                result[key] = item
            else:
                fallback = "NONOCLAW_" + re.sub("[^A-Z0-9_]", "_", field.upper())
                result[key] = "$" + next((name for name, v in env.items()
                                          if v == item and REFERENCE.fullmatch("$" + name)), fallback)
        else:
            result[key] = sanitize(item, env, field)
    return result
