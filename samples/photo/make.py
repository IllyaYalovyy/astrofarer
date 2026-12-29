"""Writes the pictures in this folder.

Needs pillow-heif 1.9, which encodes HEIC with x265, and Pillow 13, which encodes AVIF with libavif.
"""

from pathlib import Path

import pillow_heif
from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
ORIENTATION = 0x0112


def save(image, name, **options):
    pillow_heif.from_pillow(image).save(HERE / name, quality=80, **options)


def portrait():
    """A yellow sun at the top left, and a red house at the right on green ground."""
    image = Image.new("RGB", (120, 160), (90, 150, 230))
    draw = ImageDraw.Draw(image)
    draw.ellipse((10, 10, 50, 50), fill=(250, 220, 40))
    draw.rectangle((0, 120, 119, 159), fill=(40, 140, 50))
    draw.rectangle((70, 80, 109, 129), fill=(200, 30, 30))
    return image


def landscape():
    """A white moon at the top right, and a black mountain at the left on blue water."""
    image = Image.new("RGB", (240, 120), (240, 140, 60))
    draw = ImageDraw.Draw(image)
    draw.ellipse((180, 10, 220, 50), fill=(255, 255, 255))
    draw.polygon([(0, 90), (50, 20), (100, 90)], fill=(20, 20, 20))
    draw.rectangle((0, 90, 239, 119), fill=(30, 60, 160))
    return image


def badge():
    """A red disc at the left and a half transparent green square at the right, on nothing."""
    image = Image.new("RGBA", (160, 80), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    draw.ellipse((10, 10, 70, 70), fill=(200, 30, 30, 255))
    draw.rectangle((90, 10, 149, 69), fill=(40, 140, 50, 128))
    return image


# As an iPhone does: the sensor's picture in tiles, and its turn both in the container and in Exif
exif = Image.Exif()
exif[ORIENTATION] = 6
turned = portrait().rotate(90, expand=True)
save(turned, "portrait.heic", exif=exif.tobytes(), tile_size=64)

# The encoder also tells the container the turn that Exif tells
turned.save(HERE / "portrait.avif", quality=80, exif=exif.tobytes())
badge().save(HERE / "badge.avif", quality=80)

# A single picture with 10 bits per color
wide = landscape()
deep = b"".join((value * 257).to_bytes(2, "little") for value in wide.tobytes())
photo = pillow_heif.from_bytes("RGB;16", wide.size, deep)
photo.save(HERE / "landscape.heif", quality=80)

save(Image.new("RGB", (30, 20), (200, 30, 30)), "small.heic")
