# Reads PowerShell commands, one per line in base64 UTF-8, and answers each with one line
# of JSON: the commands in it as PowerShell itself parses and binds them, and the
# constructs a static check can't see through. Facts only; hame decides what they allow.
# Runs with -NoProfile, so only built-in aliases and commands exist.

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$Language = 'System.Management.Automation.Language'

# The command a name runs, read literally: `?` is an alias, not a wildcard.
function Find-Command($name) {
    Get-Command ([System.Management.Automation.WildcardPattern]::Escape($name)) -ErrorAction Ignore |
        Select-Object -First 1
}

# An element as a word: a literal's value, a parameter under its bound name, anything else as
# written.
function Get-ElementText($element, $bound) {
    if ($element -is [System.Management.Automation.Language.CommandParameterAst]) {
        $name = $bound[$element]
        if (-not $name) { $name = $element.ParameterName }
        $text = "-$name"
        if ($element.Argument) { $text += ':' + $element.Argument.Extent.Text }
        return $text
    }
    if ($element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
        return $element.Value
    }
    $element.Extent.Text
}

# The value of an argument if it's known before the command runs.
function Get-StaticValue($ast) {
    if ($ast -is [System.Management.Automation.Language.StringConstantExpressionAst] -or
        $ast -is [System.Management.Automation.Language.ConstantExpressionAst]) {
        return @{ known = $true; values = @([string]$ast.Value) }
    }
    if ($ast -is [System.Management.Automation.Language.ArrayLiteralAst]) {
        $values = @()
        foreach ($element in $ast.Elements) {
            $value = Get-StaticValue $element
            if (-not $value.known) { return @{ known = $false; values = @() } }
            $values += $value.values
        }
        return @{ known = $true; values = $values }
    }
    @{ known = $false; values = @() }
}

# Whether `$ast` runs inside a script block or loop body of the command line, so it may run
# any number of times.
function Test-Repeated($ast) {
    for ($parent = $ast.Parent; $parent; $parent = $parent.Parent) {
        if ($parent -is [System.Management.Automation.Language.ScriptBlockExpressionAst] -or
            $parent -is [System.Management.Automation.Language.LoopStatementAst]) {
            return $true
        }
    }
    $false
}

function Read-Command($ast, $inner) {
    $name = $ast.GetCommandName()
    $resolved = $name
    $kind = 'Unknown'
    $complete = $null -ne $name
    $bound = @{}
    $params = [ordered]@{}

    if ($name) {
        $command = Find-Command $name
        # An alias's resolved command is empty until its module loads; its definition isn't.
        while ($command -and $command.CommandType -eq 'Alias') {
            $command = Find-Command $command.Definition
        }
        if ($command) {
            $kind = [string]$command.CommandType
            # Programs and scripts keep the name they were run by: `npm` runs npm.ps1.
            if ($kind -eq 'Cmdlet' -or $kind -eq 'Function') { $resolved = $command.Name }
        }
    }
    if ($kind -eq 'Cmdlet' -or $kind -eq 'Function') {
        $binding = [System.Management.Automation.Language.StaticParameterBinder]::BindCommand($ast, $true)
        if ($binding.BindingExceptions.Count -gt 0) { $complete = $false }
        foreach ($entry in $binding.BoundParameters.GetEnumerator()) {
            $result = $entry.Value
            if ($result.Parameter) {
                $value = Get-StaticValue $result.Value
                if ($result.Parameter.ParameterType -eq [switch]) {
                    $value = @{ known = $true; values = @('True') }
                }
                $params[$entry.Key] = @{ known = $value.known; values = @($value.values) }
                if ($result.Value -is [System.Management.Automation.Language.CommandParameterAst]) {
                    $bound[$result.Value] = $entry.Key
                }
            } else {
                $complete = $false
            }
        }
        # Parameters written with a name, whatever value they took.
        foreach ($element in $ast.CommandElements) {
            if ($element -is [System.Management.Automation.Language.CommandParameterAst] -and -not $bound[$element]) {
                foreach ($entry in $binding.BoundParameters.GetEnumerator()) {
                    $param = $entry.Value.Parameter
                    if (-not $param) { continue }
                    $names = @($param.Name) + @($param.Aliases)
                    if ($names | Where-Object { $_ -like "$($element.ParameterName)*" }) {
                        $bound[$element] = $entry.Key
                        break
                    }
                }
                if (-not $bound[$element]) { $complete = $false }
            }
        }
    }

    $elements = @($ast.CommandElements)
    $first = if ($name) { $resolved } else { $elements[0].Extent.Text }
    $words = @($first) + @($elements | Select-Object -Skip 1 | ForEach-Object { Get-ElementText $_ $bound })
    $written = @($elements | ForEach-Object { $_.Extent.Text })
    $static = $true
    $scriptBlocks = 0
    foreach ($element in ($elements | Select-Object -Skip 1)) {
        $value = $element
        if ($element -is [System.Management.Automation.Language.CommandParameterAst]) {
            $value = $element.Argument
            if (-not $value) { continue }
        }
        if ($value -is [System.Management.Automation.Language.ScriptBlockExpressionAst]) {
            $scriptBlocks++
        } elseif (-not (Get-StaticValue $value).known) {
            $static = $false
        }
    }

    $redirects = @()
    foreach ($redirect in $ast.Redirections) {
        if ($redirect -is [System.Management.Automation.Language.FileRedirectionAst]) {
            $target = Get-StaticValue $redirect.Location
            $isNull = $redirect.Location -is [System.Management.Automation.Language.VariableExpressionAst] -and
                $redirect.Location.VariablePath.UserPath -eq 'null'
            if (-not $isNull) {
                $redirects += @{ known = $target.known; target = ($target.values -join ',') }
            }
        }
    }

    @{
        name = $resolved
        kind = $kind
        words = $words
        written = $written
        params = $params
        static = $static
        complete = $complete
        scriptBlocks = $scriptBlocks
        repeated = $inner -or (Test-Repeated $ast)
        dotSourced = $ast.InvocationOperator -eq 'Dot'
        redirects = $redirects
    }
}

# Every command in `$ast` (commands in static script strings given to Invoke-Expression or
# a PowerShell included), and the constructs that can't be checked.
function Read-Script($ast, $inner) {
    $commands = @()
    $unknowable = @()
    $nodes = $ast.FindAll({ $true }, $true)
    foreach ($node in $nodes) {
        if ($node -is [System.Management.Automation.Language.CommandAst]) {
            $command = Read-Command $node $inner
            $commands += $command
            if (-not $node.GetCommandName()) { $unknowable += 'a command whose name is computed' }
            $script = $null
            if ($command.name -eq 'Invoke-Expression' -and $command.params.Contains('Command') -and $command.params['Command'].known) {
                $script = $command.params['Command'].values -join ' '
            }
            if ($command.name -match '^(powershell|pwsh)(\.exe)?$') {
                $elements = @($node.CommandElements)
                for ($i = 1; $i -lt $elements.Count - 1; $i++) {
                    $flag = $elements[$i]
                    if ($flag -is [System.Management.Automation.Language.CommandParameterAst] -and 'command' -like "$($flag.ParameterName)*") {
                        $value = Get-StaticValue $elements[$i + 1]
                        if ($value.known) { $script = $value.values -join ' ' }
                    }
                }
            }
            if ($script) {
                $innerAst = [System.Management.Automation.Language.Parser]::ParseInput($script, [ref]$null, [ref]$null)
                $nested = Read-Script $innerAst $true
                $commands += $nested.commands
            }
        } elseif ($node -is [System.Management.Automation.Language.InvokeMemberExpressionAst]) {
            $unknowable += 'a .NET method call'
        } elseif ($node -is [System.Management.Automation.Language.FunctionDefinitionAst]) {
            $unknowable += 'a function definition'
        } elseif ($node -is [System.Management.Automation.Language.AssignmentStatementAst]) {
            $target = $node.Left
            while ($target -is [System.Management.Automation.Language.ConvertExpressionAst]) { $target = $target.Child }
            if ($target -isnot [System.Management.Automation.Language.VariableExpressionAst] -or
                -not $target.VariablePath.IsUnqualified) {
                $unknowable += 'an assignment outside plain variables'
            }
        } elseif ($node -is [System.Management.Automation.Language.TypeDefinitionAst] -or
                  $node -is [System.Management.Automation.Language.UsingStatementAst]) {
            $unknowable += 'a type or using statement'
        }
    }

    @{ commands = $commands; unknowable = $unknowable }
}

while ($null -ne ($line = [Console]::In.ReadLine())) {
    try {
        $text = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($line))
        $errors = $null
        $ast = [System.Management.Automation.Language.Parser]::ParseInput($text, [ref]$null, [ref]$errors)
        $script = Read-Script $ast $false
        $answer = @{
            errors = @($errors | ForEach-Object { $_.Message })
            commands = @($script.commands)
            unknowable = @($script.unknowable | Select-Object -Unique)
        }
    } catch {
        $answer = @{ errors = @("the parser failed: $_"); commands = @(); unknowable = @() }
    }
    [Console]::Out.WriteLine((ConvertTo-Json -InputObject $answer -Compress -Depth 8))
    [Console]::Out.Flush()
}
