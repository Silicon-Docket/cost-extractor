# Builds and packages the portable Windows distribution:
#   dist\CostExtractor\CostExtractor.exe + tesseract\ + trocr\ + DirectML.dll
#   dist\CostExtractor-win64.zip
param(
    [switch]$SkipBuild,
    [switch]$NoHandwriting,
    [switch]$NoZip,
    [string]$TesseractDir
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$features = @()
if (-not $NoHandwriting -and
    (Test-Path 'vendor\trocr\encoder_model_quantized.onnx') -and
    (Test-Path 'vendor\trocr\decoder_model_quantized.onnx') -and
    (Test-Path 'vendor\trocr\tokenizer.json')) {
    $features = @('--features', 'handwriting')
}

if (-not $SkipBuild) {
    Write-Host "Building release (features: $($features -join ' '))..."
    & cargo build --release --locked @features
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}

$dist = Join-Path $root 'dist\CostExtractor'
New-Item -ItemType Directory -Force -Path $dist | Out-Null

Copy-Item (Join-Path $root 'target\release\CostExtractor.exe') (Join-Path $dist 'CostExtractor.exe') -Force
$directml = Join-Path $root 'target\release\DirectML.dll'
if (Test-Path $directml) {
    Copy-Item $directml (Join-Path $dist 'DirectML.dll') -Force
}
Copy-Item (Join-Path $root 'README.md') (Join-Path $dist 'README.md') -Force

$modelSrc = Join-Path $root 'vendor\trocr'
if (Test-Path (Join-Path $modelSrc 'tokenizer.json')) {
    New-Item -ItemType Directory -Force -Path (Join-Path $dist 'trocr') | Out-Null
    Copy-Item (Join-Path $modelSrc '*') (Join-Path $dist 'trocr') -Force
} else {
    Write-Warning 'vendor\trocr not found; the packaged app will not include the handwriting model.'
}

$tessCandidates = @()
if ($TesseractDir) { $tessCandidates += $TesseractDir }
$tessCandidates += @(
    (Join-Path $root 'vendor\tesseract'),
    'C:\Program Files\Tesseract-OCR',
    (Join-Path $dist 'tesseract')
)
$tessSrc = $tessCandidates |
    Where-Object { $_ -and (Test-Path (Join-Path $_ 'tesseract.exe')) } |
    Select-Object -First 1
if (-not $tessSrc) {
    throw 'Tesseract not found. Vendor it at vendor\tesseract or pass -TesseractDir.'
}

$tessDst = Join-Path $dist 'tesseract'
New-Item -ItemType Directory -Force -Path $tessDst | Out-Null
Copy-Item (Join-Path $tessSrc 'tesseract.exe') $tessDst -Force
Get-ChildItem $tessSrc -Filter *.dll -File | Copy-Item -Destination $tessDst -Force

$tessDataSrc = Join-Path $tessSrc 'tessdata'
$tessDataDst = Join-Path $tessDst 'tessdata'
New-Item -ItemType Directory -Force -Path $tessDataDst | Out-Null
Copy-Item (Join-Path $tessDataSrc 'eng.traineddata') $tessDataDst -Force
if (Test-Path (Join-Path $tessDataSrc 'configs')) {
    Copy-Item (Join-Path $tessDataSrc 'configs') (Join-Path $tessDataDst 'configs') -Recurse -Force
}

if (-not $NoZip) {
    $zip = Join-Path $root 'dist\CostExtractor-win64.zip'
    Remove-Item $zip -ErrorAction SilentlyContinue
    Push-Location (Join-Path $root 'dist')
    try {
        & tar.exe -a -c -f (Split-Path -Leaf $zip) CostExtractor
        if ($LASTEXITCODE -ne 0) { throw 'zip creation failed' }
    } finally {
        Pop-Location
    }
    Write-Host "Created $zip"
}

Write-Host "Ready: $(Join-Path $dist 'CostExtractor.exe')"
