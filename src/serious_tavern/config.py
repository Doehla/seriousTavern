"""Application configuration, loaded via pydantic-settings.

Settings come from environment variables (prefixed ``ST_``) and an optional
local ``.env`` file.
"""

from pydantic_settings import BaseSettings, SettingsConfigDict


class Settings(BaseSettings):
    """Runtime settings for the Serious Tavern backend."""

    model_config = SettingsConfigDict(env_prefix="ST_", env_file=".env", extra="ignore")

    app_name: str = "Serious Tavern"
    debug: bool = False
