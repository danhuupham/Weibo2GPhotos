# WinPS 5.1 MTA. The caller supplies the shared verified Framework UIA loader.
# Only query descendants of this fixture HWND. Emit no arbitrary UI names or values.
Mark-Stage 'from_handle'
$root = $A::FromHandle([IntPtr]([long]$env:W2G_UIA_HWND))
$owner = [int]$env:W2G_UIA_PID
if ($null -eq $root -or $root.Current.ProcessId -ne $owner) { throw 'Unexpected owner' }
[string[]]$names = $env:W2G_UIA_NAMES.Split([char]'|')
$scope = [System.Windows.Automation.TreeScope]::Descendants
$windowType = [System.Windows.Automation.ControlType]::Window
$menuType = [System.Windows.Automation.ControlType]::Menu
$windows = $P::new($A::ControlTypeProperty, $windowType)
$menus = $P::new($A::ControlTypeProperty, $menuType)
if ($root.FindFirst($scope, $menus)) { throw 'Unrequested menu' }
$conditions = @($P::new($A::HasKeyboardFocusProperty, $true), $windows)
foreach ($name in $names) { $conditions += $P::new($A::NameProperty, $name) }
$query = [System.Windows.Automation.OrCondition]::new([System.Windows.Automation.Condition[]]$conditions)
function Read-FixtureNodes($element, [string]$tag) {
    $nodes = $element.FindAll($scope, $query)
    if ($nodes.Count -gt 256) { throw 'Too many nodes in the fixture' }
    foreach ($node in $nodes) {
        $current = $node.Current
        if ($current.ProcessId -ne $owner) { throw 'Unexpected node owner' }
        $index = [Array]::IndexOf($names, [string]$current.Name)
        $focused = [int]$current.HasKeyboardFocus
        if ($index -lt 0 -and ($focused -eq 0 -or $current.ControlType -eq $windowType)) {
            throw 'Unexpected overlay or node changed during snapshot'
        }
        $id = $node.GetRuntimeId() -join ':'
        $visible = [int](-not $current.IsOffscreen)
        $enabled = [int]$current.IsEnabled
        [Console]::Out.WriteLine("UIA_ROW|${tag}|${index}|$($current.ControlType.Id)|${visible}|${enabled}|${focused}|${id}")
    }
}
Mark-Stage 'find_all'
Read-FixtureNodes $root 'A'
$dialogs = $root.FindAll($scope, $windows)
if ($dialogs.Count -gt 1) { throw 'Ambiguous fixture overlay' }
if ($dialogs.Count -eq 1) { Read-FixtureNodes ($dialogs[0]) 'D' }
[Console]::Out.WriteLine('UIA_OK')
