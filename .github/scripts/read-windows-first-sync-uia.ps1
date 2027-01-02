# WinPS 5.1 MTA. The caller supplies the shared verified Framework UIA loader.
# Only query descendants of this fixture HWND. Emit no arbitrary UI names or values.
Mark-Stage 'from_handle'
$root = $A::FromHandle([IntPtr]([long]$env:W2G_UIA_HWND))
$owner = [int]$env:W2G_UIA_PID
if ($null -eq $root -or $root.Current.ProcessId -ne $owner) { throw 'Unexpected owner' }
Mark-Stage 'conditions'
[string[]]$names = $env:W2G_UIA_NAMES.Split([char]'|')
$scope = [System.Windows.Automation.TreeScope]::Descendants
$windowType = [System.Windows.Automation.ControlType]::Window
$menuType = [System.Windows.Automation.ControlType]::Menu
$windows = $P::new($A::ControlTypeProperty, $windowType)
$menus = $P::new($A::ControlTypeProperty, $menuType)
$conditions = @($P::new($A::HasKeyboardFocusProperty, $true), $windows)
foreach ($name in $names) { $conditions += $P::new($A::NameProperty, $name) }
$query = [System.Windows.Automation.OrCondition]::new([System.Windows.Automation.Condition[]]$conditions)
# A pending worker can replace Activity nodes while the driver is observing
# their completion. Fetch exactly the needed properties in each fresh FindAll
# request, not independent live property calls on nodes from an older tree.
$cache = [System.Windows.Automation.CacheRequest]::new()
$cache.TreeScope = [System.Windows.Automation.TreeScope]::Element
$cache.TreeFilter = [System.Windows.Automation.Automation]::RawViewCondition
$cache.AutomationElementMode = [System.Windows.Automation.AutomationElementMode]::None
foreach ($property in @($A::ProcessIdProperty, $A::NameProperty, $A::HasKeyboardFocusProperty,
        $A::ControlTypeProperty, $A::IsOffscreenProperty, $A::IsEnabledProperty, $A::RuntimeIdProperty)) {
    $cache.Add($property)
}
$records = [Collections.Generic.List[string]]::new()
function Read-FixtureNodes($element, [string]$tag) {
    Mark-Stage 'find_all'
    $cache.Push()
    try { $nodes = $element.FindAll($scope, $query) }
    finally { $cache.Pop() }
    if ($nodes.Count -gt 256) { throw 'Too many nodes in the fixture' }
    Mark-Stage 'nodes'
    foreach ($node in $nodes) {
        $snapshot = $node.Cached
        if ($snapshot.ProcessId -ne $owner) { throw 'Unexpected node owner' }
        $index = [Array]::IndexOf($names, [string]$snapshot.Name)
        $focused = [int]$snapshot.HasKeyboardFocus
        if ($index -lt 0 -and ($focused -eq 0 -or $snapshot.ControlType -eq $windowType)) {
            throw 'Unexpected overlay or node changed during snapshot'
        }
        $id = $node.GetCachedPropertyValue($A::RuntimeIdProperty) -join ':'
        $visible = [int](-not $snapshot.IsOffscreen)
        $enabled = [int]$snapshot.IsEnabled
        $records.Add("UIA_ROW|${tag}|${index}|$($snapshot.ControlType.Id)|${visible}|${enabled}|${focused}|${id}")
    }
}
Mark-Stage 'find_all'
if ($root.FindFirst($scope, $menus)) { throw 'Unrequested menu' }
Read-FixtureNodes $root 'A'
Mark-Stage 'find_all'
$dialogs = $root.FindAll($scope, $windows)
if ($dialogs.Count -gt 1) { throw 'Ambiguous fixture overlay' }
if ($dialogs.Count -eq 1) { Read-FixtureNodes ($dialogs[0]) 'D' }
# A failed root or modal read must emit only the sanitized error marker
# from UIA_END, never a partial response that masks the underlying stage.
Mark-Stage 'serialize'
foreach ($record in $records) { [Console]::Out.WriteLine($record) }
[Console]::Out.WriteLine('UIA_OK')
