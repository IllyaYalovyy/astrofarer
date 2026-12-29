# Photo fixtures

Made by [make.py](make.py), which encodes HEIC and HEIF with x265, and AVIF with libavif.

| Fixture | What it holds |
| --- | --- |
| `portrait.heic` | Tiles that the container and Exif both say to turn, as in iPhone photos |
| `landscape.heif` | One picture with 10 bits per color |
| `small.heic` | One picture of 30x20 pixels, cropped from the 64x64 pixels that are encoded |
| `portrait.avif` | The picture of `portrait.heic`, which the container and Exif both say to turn |
| `badge.avif` | A picture with opaque, half transparent and fully transparent parts |
