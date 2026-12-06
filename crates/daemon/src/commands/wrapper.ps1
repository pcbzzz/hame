# Runs HAME_COMMAND in HAME_DIR, records the folder it ends in to HAME_CWD_FILE and exits
# with its status: a native program's exit code, else 1 if any cmdlet reported an error.
# The variables are gone before the command runs.

$__hame_command = $env:HAME_COMMAND
$__hame_cwd = $env:HAME_CWD_FILE
Set-Location -LiteralPath $env:HAME_DIR
Remove-Item Env:HAME_COMMAND, Env:HAME_DIR, Env:HAME_CWD_FILE
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [Console]::OutputEncoding
# PowerShell 7 colors errors even in a file.
if ($PSStyle) { $PSStyle.OutputRendering = 'PlainText' }

$global:LASTEXITCODE = 0
$Error.Clear()
$__hame_status = 0
try {
    Invoke-Expression $__hame_command
} catch {
    [Console]::Error.WriteLine(($_ | Out-String).TrimEnd())
    $__hame_status = 1
}
if ($LASTEXITCODE) {
    $__hame_status = $LASTEXITCODE
} elseif ($Error.Count -gt 0) {
    $__hame_status = 1
}

[System.IO.File]::WriteAllText($__hame_cwd, (Get-Location).ProviderPath)
exit $__hame_status
