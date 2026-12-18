"""Offline, single-model worker embedded by cohere.rs. stdout is the private reply pipe."""

import json
import sys

replies = sys.stdout
sys.stdout = sys.stderr

import mlx.core as mx
import numpy as np
from mlx_audio.stt import load


def reply(**message):
    print(json.dumps(message), file=replies, flush=True)


def recognize(pcm, language, **options):
    result = model.generate(
        pcm,
        sample_rate=16_000,
        language=language,
        transcript_mode="verbatim",
        word_timestamps=False,
        **options,
    )
    mx.synchronize()
    return result.text.strip()


def warm_up():
    # Touch the encoder and decoder, without generating a transcript on silence.
    recognize(np.zeros(16_000, dtype=np.float32), "auto", max_tokens=1)
    reply(ready=True)


model = load(sys.argv[1])
mx.eval(model.parameters())
# Pay the first Metal kernel compilation cost at selection time.
warm_up()
stream = sys.stdin.buffer
while header := stream.readline():
    request = json.loads(header)
    size = request["samples"] * 4
    if not size:
        warm_up()
        continue
    data = stream.read(size)
    if len(data) != size:
        break
    reply(text=recognize(np.frombuffer(data, dtype="<f4"), request["language"]))
