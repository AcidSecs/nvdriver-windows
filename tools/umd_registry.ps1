<#
.SYNOPSIS
    User-mode driver (UMD) registry contract shared by package_driver.ps1 and install_driver.ps1.

.DESCRIPTION
    nvdriver_wddm.sys delegates Direct3D, Vulkan, OpenGL and OpenCL to the NVIDIA user-mode
    libraries already present in the machine's own DriverStore (nothing is redistributed).
    Windows and the Khronos loaders find those libraries through values on the display
    adapter's class key ("software key"):

        D3D9-12   UserModeDriverName / UserModeDriverNameWoW / InstalledDisplayDrivers
        D3D12     UserModeDriverCompiler(+Wow), UserModeDListDriverName(+Wow)
        Vulkan    VulkanDriverName(+WoW), VulkanImplicitLayers(+Wow), VulkanSC*
        OpenGL    OpenGLDriverName(+WoW), OpenGLFlags(+WoW), OpenGLVersion(+WoW)
        OpenCL    OpenCLDriverName(+Wow)
        OptiX     DriverSupportModules

    The names, value kinds and element counts below are the ones observed [O] on the class key
    written by the stock 621.47 (32.0.16.2147) nv_dispi.inf on an RTX 5090.

    Every value that names a DriverStore file is emitted only when that file exists in
    -UmdDir, and all of them come from the same directory. Registering only the 64-bit D3D
    values leaves Vulkan, OpenCL and 32-bit applications without a driver, or worse, pointing
    at whatever an earlier NVIDIA package left on the reused class key: Windows deletes that
    package's directory later and the Vulkan loader then reports "Found no drivers".
#>

function Get-NvUmdRegistryValues {
    [CmdletBinding()]
    param([Parameter(Mandatory = $true)][string]$UmdDir)

    $UmdDir = $UmdDir.TrimEnd('\')
    $p = { param($leaf) Join-Path $UmdDir $leaf }
    $has = { param($leaf) Test-Path -LiteralPath (Join-Path $UmdDir $leaf) -PathType Leaf }
    $rows = New-Object System.Collections.Generic.List[object]
    $add = {
        param([string]$Name, [string]$Kind, $Value)
        $rows.Add([pscustomobject]@{ Name = $Name; Kind = $Kind; Value = $Value })
    }
    # A file-backed value: $Count copies of the full path, or nothing when the file is absent.
    $file = {
        param([string]$Name, [string]$Kind, [string]$Leaf, [int]$Count = 1)
        if (& $has $Leaf) {
            $full = & $p $Leaf
            if ($Kind -eq 'MultiString') { & $add $Name $Kind (@($full) * $Count) }
            else { & $add $Name $Kind $full }
            return $true
        }
        return $false
    }

    # Direct3D. InstalledDisplayDrivers holds one comma-joined entry per bitness.
    $installed = @()
    if (& $file 'UserModeDriverName' 'MultiString' 'nvldumdx.dll' 4) {
        $installed += ((@(& $p 'nvldumdx.dll') * 4) -join ',')
    }
    if (& $file 'UserModeDriverNameWoW' 'MultiString' 'nvldumd.dll' 4) {
        $installed += ((@(& $p 'nvldumd.dll') * 4) -join ',')
    }
    if ($installed.Count) { & $add 'InstalledDisplayDrivers' 'MultiString' $installed }
    [void](& $file 'UserModeDriverCompiler' 'String' 'nvd3d12scx.dll')
    [void](& $file 'UserModeDriverCompilerWow' 'String' 'nvd3d12sc.dll')
    [void](& $file 'UserModeDListDriverName' 'MultiString' 'nvdlistx.dll')
    [void](& $file 'UserModeDListDriverNameWow' 'MultiString' 'nvdlist.dll')

    # Direct3D 12 in WSL 2, which sees all of the DriverStore as /usr/lib/wsl/drivers.
    [void](& $file 'UserModeDriverNameWsl' 'MultiString' 'libnvwgf2umx.so')

    # Vulkan (the loader reads the ICD manifest path, and the same manifest as implicit layer).
    [void](& $file 'VulkanDriverName' 'String' 'nv-vk64.json')
    [void](& $file 'VulkanImplicitLayers' 'String' 'nv-vk64.json')
    [void](& $file 'VulkanDriverNameWoW' 'String' 'nv-vk32.json')
    [void](& $file 'VulkanImplicitLayersWow' 'String' 'nv-vk32.json')
    [void](& $file 'VulkanSCDriverName' 'String' 'nv-vksc64.json')
    [void](& $file 'VulkanSCImplicitLayers' 'String' 'nv-vksc64.json')

    # OpenGL.
    if (& $file 'OpenGLDriverName' 'MultiString' 'nvoglv64.dll') {
        & $add 'OpenGLFlags' 'DWord' 3
        & $add 'OpenGLVersion' 'DWord' 0x1000
    }
    if (& $file 'OpenGLDriverNameWoW' 'MultiString' 'nvoglv32.dll') {
        & $add 'OpenGLFlagsWoW' 'DWord' 3
        & $add 'OpenGLVersionWoW' 'DWord' 0x1000
    }

    # OpenCL.
    [void](& $file 'OpenCLDriverName' 'String' 'nvopencl64.dll')
    [void](& $file 'OpenCLDriverNameWow' 'String' 'nvopencl32.dll')

    # What NVIDIA's libraries load from each other by name. nvoptix.dll, nvrtum64.dll and
    # nvobjectloader64.dll look next to the nvldumdx.dll of the program, then in the DriverStore
    # folder of the display driver, and then in this value, where only full paths count. Without
    # Direct3D in the program it has to be this value: the folder of nvdriver_wddm.sys is not the
    # one of these files. OptiX did not start without it (it found no nvrtum64.dll).
    # [O] Stock has nvopencl64.dll in it with its path, and the names of its files in System32,
    # which Windows gives to a container. They stay.
    $modules = @('nvopencl64.dll', 'nvrtum64.dll', 'nvgpucomp64.dll', 'nvcudart_hybrid64.dll',
        'nvtileiras64.dll', 'nvvm70.dll', 'nvdxgdmal64.dll')
    $modules = @($modules | Where-Object { & $has $_ } | ForEach-Object { & $p $_ })
    $system = @('nvapi64.dll', 'nvcompiler.dll', 'nvcuda.dll', 'nvcuvid.dll', 'nvDecMFTMjpeg.dll',
        'NvFBC64.dll', 'NvIFR64.dll', 'nvptxJitCompiler.dll', 'nvEncMFTH264x.dll',
        'nvEncMFThevcx.dll', 'nvEncodeAPI64.dll', 'nvcudadebugger.dll')
    $system32 = Join-Path "$env:SystemRoot" 'System32'
    $modules += @($system | Where-Object { Test-Path -LiteralPath (Join-Path $system32 $_) })
    if ($modules.Count) { & $add 'DriverSupportModules' 'MultiString' $modules }

    return $rows.ToArray()
}

# Every value name this contract owns, including the ones Get-NvUmdRegistryValues leaves out
# when a file is missing. Used to clear values inherited from an earlier driver package.
function Get-NvUmdRegistryNames {
    @('UserModeDriverName', 'UserModeDriverNameWoW', 'InstalledDisplayDrivers',
      'UserModeDriverCompiler', 'UserModeDriverCompilerWow',
      'UserModeDListDriverName', 'UserModeDListDriverNameWow', 'UserModeDriverNameWsl',
      'VulkanDriverName', 'VulkanImplicitLayers', 'VulkanDriverNameWoW', 'VulkanImplicitLayersWow',
      'VulkanSCDriverName', 'VulkanSCImplicitLayers',
      'OpenGLDriverName', 'OpenGLFlags', 'OpenGLVersion',
      'OpenGLDriverNameWoW', 'OpenGLFlagsWoW', 'OpenGLVersionWoW',
      'OpenCLDriverName', 'OpenCLDriverNameWow',
      'DriverSupportModules', 'DriverSupportModulesWow')
}

# INF AddReg lines ("HKR,, Name, flags, value[,value...]") for a machine-local package.
function ConvertTo-NvUmdInfAddReg {
    [CmdletBinding()]
    param([Parameter(Mandatory = $true)][object[]]$Values)

    foreach ($v in $Values) {
        switch ($v.Kind) {
            'MultiString' {
                # 0x00010000 replaces the value. With 0x00010002 (NOCLOBBER) the one of the driver
                # that was there before stayed on the reused class key: OptiX did not find its files.
                $quoted = ($v.Value | ForEach-Object { '"' + $_ + '"' }) -join ','
                'HKR,, {0}, 0x00010000, {1}' -f $v.Name, $quoted
            }
            'String' { 'HKR,, {0}, 0x00000000, "{1}"' -f $v.Name, $v.Value }
            'DWord' { 'HKR,, {0}, 0x00010001, 0x{1:X8}' -f $v.Name, [int]$v.Value }
            default { throw "Unsupported registry kind $($v.Kind) for $($v.Name)" }
        }
    }
}

# Write the contract to an adapter class key. Values the contract owns but cannot back with a
# file in -UmdDir are removed when they still point into a DriverStore directory, so a stale
# path from an earlier package never survives.
function Set-NvUmdRegistryValues {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$KeyPath,
        [Parameter(Mandatory = $true)][string]$UmdDir
    )

    $values = @(Get-NvUmdRegistryValues -UmdDir $UmdDir)
    $written = @{}
    foreach ($v in $values) {
        Set-ItemProperty -Path $KeyPath -Name $v.Name -Type $v.Kind -Value $v.Value
        $written[$v.Name] = $true
    }
    $prefix = (Join-Path $UmdDir '').ToLowerInvariant()
    $key = Get-Item -Path $KeyPath
    foreach ($name in Get-NvUmdRegistryNames) {
        if ($written.ContainsKey($name) -or ($key.GetValueNames() -notcontains $name)) { continue }
        $foreign = @($key.GetValue($name)) | Where-Object {
            "$_" -match '\\DriverStore\\FileRepository\\' -and
            !("$_".ToLowerInvariant().Contains($prefix))
        }
        if ($foreign) { Remove-ItemProperty -Path $KeyPath -Name $name }
    }
    return $values
}
