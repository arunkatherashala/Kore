Gem::Specification.new do |spec|
  spec.name          = "kore-fileformat"
  spec.version       = "1.8.21"
  spec.authors       = ["Sai Arun Kumar Katherashala"]
  spec.email         = ["arunkatherashala@gmail.com"]

  spec.summary       = "KORE Binary Format — columnar file format (Ruby early-preview FFI binding: numeric columns only; encryption, version history, stats and bloom APIs are not yet implemented)"
  spec.description   = "KORE: Single-file columnar format with target feature set incl. CRC32, " \
                       "ZSTD compression, Bloom filters, AES-256-GCM encryption, schema evolution, " \
                       "MVCC time travel, partition evolution, row-level deletes. Ruby binding is an early preview (numeric columns only)."
  spec.homepage      = "https://github.com/arunkatherashala/Kore"
  spec.license       = "MIT"

  spec.required_ruby_version = ">= 2.7.0"

  spec.metadata["homepage_uri"]    = spec.homepage
  spec.metadata["source_code_uri"] = "https://github.com/arunkatherashala/Kore"
  spec.metadata["changelog_uri"]   = "https://github.com/arunkatherashala/Kore/blob/release/v0.1.0/CHANGELOG.md"

  spec.files = ["kore_fileformat.rb", "README.md"]
  spec.require_paths = ["."]

  # koffi-equivalent for Ruby is built-in Fiddle — no extra gem needed
end
