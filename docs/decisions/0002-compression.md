# 0002 — Per-segment zstd inside bundles; media uncompressed; tar only for transport

Status: accepted (2026-12)

* Record segments are single Zstandard frames (RFC 8878, content checksum on),
  rolled at ~64 MiB uncompressed. Discord JSON compresses ~10–20× (≈60 B per
  message measured on synthetic data), and segmenting keeps random access and
  bounds the cost of a damaged file.
* Blobs (images, video, files) are stored uncompressed: they are already
  compressed, and storing them raw means a blob is directly openable and its
  name is the SHA-256 of what you see.
* A whole-repository `.tar.zst` (`ostrakon pack`) is for cold storage and
  transport only. It is never the working format: it would forbid incremental
  appends and random access, and one corrupt byte early in a solid stream can
  cost everything after it.
* Filesystem compression (btrfs `compress=zstd`) is compatible but not relied
  upon, since archives move between filesystems.
