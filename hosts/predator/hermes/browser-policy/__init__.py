from toolsets import create_custom_toolset


def register(ctx):
    create_custom_toolset(
        "browser-unsupported",
        "Browser tools unavailable through the shared Camofox controller.",
        tools=[
            "browser_console",
            "browser_vault",
        ],
        includes=["browser-cdp", "browser-use"],
    )
