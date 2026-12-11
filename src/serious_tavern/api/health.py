"""Health check endpoint, used by CI, tooling, and runtime monitoring."""

from fastapi import APIRouter
from pydantic import BaseModel

from serious_tavern import __version__

router = APIRouter(tags=["health"])


class HealthResponse(BaseModel):
    """Response body for the health endpoint."""

    status: str
    version: str


@router.get("/health", response_model=HealthResponse)
def health() -> HealthResponse:
    """Report that the service is up."""
    return HealthResponse(status="ok", version=__version__)
