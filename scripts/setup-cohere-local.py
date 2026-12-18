"""Install the optional offline Cohere Transcribe 2 engine for Uttr on Apple Silicon."""

import argparse
import hashlib
import platform
import shutil
import subprocess
import tempfile
from pathlib import Path

APP = Path.home() / "Library/Application Support/com.pais.uttr"
RUNTIME = APP / "runtimes/cohere-mlx-0.6.12"
MODEL = "cohere-transcribe-2.0-8bit"
REVISION = "062c60e1cbad7fdb2591235b569fb8ba6b709f8b"
FILES = {
    "alignment_tokenizer/tokenizer.json": "f8cc0473d6eddf38289a2084c3a12bbf211911ff95819fe5f3ee43c113bb1587",
    "alignment_tokenizer/tokenizer_config.json": "0c661b8af99274bf302673793b8e85ae90050d330a8be42cf121f61c64c75f68",
    "config.json": "9f549dacb6e740d85d5ff8900cd0fc68d8388a8265a18f78f19a1a20018370ed",
    "generation_config.json": "66f1c7bee7c16a0ec29b660a9c178693aa3aebc527b5b49491eae5485f947bf4",
    "model.safetensors.index.json": "6b7e26740d5bca27189ccf01dd7ad9b51a1c31cc1c73ec9cc83ce7befde6cf13",
    "processor_config.json": "c6b8badb39b4621af0348edf9c2fca088ff178d8b6e664933c5023ced493b773",
    "special_tokens_map.json": "d385b32b139031cd70ae6d5010b6ad47803e4e5e672418a8e2a10353eddb09bf",
    "tokenizer.json": "e1d0e811976d86979b8d4320d26b52c626b45588b1d9bb39846613bdb054fee5",
    "tokenizer_config.json": "9acb489676f6933e83f121cb0974d1f055b283dca5b7bf7c99cc647c7942abc3",
    "model.safetensors": "e9b0b6e871d69f3a79567a335775d1db33cf88c5cfec6f90f2f0f2bdb43f8571",
}


def verify(directory):
    for name, expected in FILES.items():
        digest = hashlib.sha256()
        with (directory / name).open("rb") as handle:
            for block in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(block)
        if digest.hexdigest() != expected:
            raise SystemExit(f"Checksum mismatch for {name} in {directory}")


def install_weights(source):
    models = APP / "models"
    models.mkdir(parents=True, exist_ok=True)
    target = models / MODEL
    if target.exists():
        verify(target)
        return
    with tempfile.TemporaryDirectory(dir=models) as temp:
        staging = Path(temp) / MODEL
        for name in FILES:
            file = staging / name
            file.parent.mkdir(parents=True, exist_ok=True)
            if source:
                shutil.copyfile(source / name, file)
            else:
                url = f"https://huggingface.co/mlx-community/{MODEL}/resolve/{REVISION}/{name}"
                subprocess.run(["curl", "-q", "-fL", "--retry", "2", "-o", file, url], check=True)
        verify(staging)
        staging.rename(target)


def main():
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        raise SystemExit("Cohere MLX requires an Apple Silicon Mac.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, help="Reuse a local copy of the pinned model")
    args = parser.parse_args()
    if not shutil.which("uv"):
        raise SystemExit("Install uv first, then rerun this script.")
    python = RUNTIME / "bin/python"
    if not python.exists():
        RUNTIME.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["uv", "venv", "--managed-python", "--python", "3.11", RUNTIME], check=True)
    subprocess.run([
        "uv", "pip", "install", "--python", python, "--link-mode", "copy",
        "mlx-audio==0.6.12", "mlx==0.32.5", "transformers==5.27.1", "soundfile==0.14.0",
    ], check=True)
    install_weights(args.source)
    print("Installed Cohere Transcribe 2. Restart Uttr to select it under Models.")


if __name__ == "__main__":
    main()
