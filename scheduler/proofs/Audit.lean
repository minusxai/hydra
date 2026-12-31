import Safety
import Lean.Util.CollectAxioms

open Lean

-- Check the elaborated declarations. A proof can depend on an axiom indirectly,
-- including through a tactic or an external definition introduced by extraction.
run_cmd do
  let header := (← getEnv).header
  let mut modules := #[`Scheduler, `Safety]
  for file in ← System.FilePath.walkDir "Proofs" do
    if file.extension == some "lean" then
      modules := modules.push (String.intercalate "." (file.withExtension "").components).toName
  let mut checked : Nat := 0
  for mod in modules do
    let some idx := header.moduleNames.idxOf? mod
      | throwError "Missing import for {mod} in Safety.lean"
    for decl in header.moduleData[idx]!.constants do
      for ax in ← collectAxioms decl.name do
        unless [`propext, `Classical.choice, `Quot.sound].contains ax do
          throwError "{decl.name} depends on {ax}"
      checked := checked + 1
  logInfo m!"Audited {checked} declarations in {modules.size} modules"
