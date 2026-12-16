# Invokes a Preen GUI-subsystem executable synchronously with redirected stdout/stderr pipes.
function Invoke-PreenCli {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [Parameter(Mandatory = $true)][string[]]$Arguments
    )
    $ResolvedExe = (Resolve-Path -LiteralPath $FilePath).Path
    $psi = [System.Diagnostics.ProcessStartInfo]::new($ResolvedExe)
    foreach ($arg in $Arguments) {
        [void]$psi.ArgumentList.Add($arg)
    }
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true

    $proc = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $proc) {
        throw "Failed to start process: $ResolvedExe"
    }
    $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
    $stderrTask = $proc.StandardError.ReadToEndAsync()
    if (-not $proc.WaitForExit(30000)) {
        try { $proc.Kill($true) } catch {}
        throw "Timed out waiting for '$ResolvedExe $($Arguments -join ' ')'"
    }
    $proc.WaitForExit()
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    if ($proc.ExitCode -ne 0) {
        throw "Command '$ResolvedExe $($Arguments -join ' ')' failed with exit code $($proc.ExitCode): $stderr"
    }
    return $stdout.Trim()
}
