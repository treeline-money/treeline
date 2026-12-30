import Together
open Aeneas Aeneas.Std Result

/-!
What's proven here is about `Together.lean`, which Aeneas makes from the Rust code.
First that the loops do what they look like, then what people care about.
-/
namespace together

deriving instance DecidableEq for Row

/-- Whether people see this row -/
def Row.isShown : Row → Bool
  | .Shown => true
  | _ => false

def Row.isHidden : Row → Bool
  | .Hidden _ => true
  | _ => false

def Versions.on (v : Versions) : Side → Row
  | .Local => v.local
  | .Hub => v.hub

def Side.other : Side → Side
  | .Local => .Hub
  | .Hub => .Local

/-- The same with the two devices swapped -/
def Versions.swap (v : Versions) : Versions :=
  { base := v.base, «local» := v.hub, hub := v.local, local_edited := v.hub_edited, hub_edited := v.local_edited }

/-! ### What the code computes, without the loops -/

@[simp, step] theorem shown_spec (r : Row) : shown r ⦃ b => b = r.isShown ⦄ := by
  cases r <;> simp [shown, Row.isShown]

@[step] theorem same_spec (a b : Row) : same a b ⦃ r => r = decide (a = b) ⦄ := by
  cases a <;> cases b <;> simp [same]

def mergeRow (v : Versions) (split : Bool) : Option Row :=
  if v.local = v.hub then some v.local
  else if v.hub = v.base then
    if v.hub_edited && !v.local.isShown then none else some v.local
  else if v.local = v.base then
    if v.local_edited && !v.hub.isShown then none else some v.hub
  else match v.local, v.hub with
    | .Hidden a, .Hidden b => if split then none else some (.Hidden (if a > b then a else b))
    | .Missing, .Hidden _ =>
      if !split && v.base.isHidden && !v.hub_edited then some .Missing else none
    | .Hidden _, .Missing =>
      if !split && v.base.isHidden && !v.local_edited then some .Missing else none
    | _, _ => none

@[step] theorem merge_row_spec (v : Versions) (split : Bool) :
    merge_row v split ⦃ r => r = mergeRow v split ⦄ := by
  obtain ⟨b, l, h, le, he⟩ := v
  cases b <;> cases l <;> cases h <;> cases le <;> cases he <;> cases split <;>
    simp [merge_row, same, shown, hidden, mergeRow, Row.isShown, Row.isHidden] <;>
    (repeat' split) <;> simp_all

theorem any_shown_spec (rows : Slice Row) :
    any_shown rows ⦃ b => b = rows.val.any Row.isShown ⦄ := by
  unfold any_shown any_shown_loop
  apply loop.spec_decr_nat
    (measure := fun (_, i) => rows.length - i.val)
    (inv := fun (found, i) => i.val ≤ rows.length ∧ found = (rows.val.take i.val).any Row.isShown)
  · rintro ⟨found, i⟩ ⟨hi, hf⟩
    unfold any_shown_loop.body
    by_cases h : i < rows.len
    · simp only [h, ite_true]
      step as ⟨r, hr⟩
      step as ⟨b, hb⟩
      have : (if b = true then ok true else ok found : Result Bool) = ok (found || b) := by
        cases b <;> simp
      rw [this]
      simp only [bind_ok]
      step as ⟨i2, hi2⟩
      have hlt : i.val < rows.val.length := by scalar_tac
      refine ⟨by scalar_tac, ?_, by scalar_tac⟩
      rw [hi2, List.take_add_one, List.any_append, hf, hb, hr]
      simp [hlt]
    · simp only [h, ite_false]
      have : rows.val.length ≤ i.val := by scalar_tac
      simp [hf, List.take_of_length_le this]
  · simp

/-- Whether one side has parts that weren't there before -/
def newPart (p : Versions) : Bool :=
  p.base = .Missing && !(p.local = .Missing && p.hub = .Missing)

theorem split_since_spec (parts : Slice Versions) :
    split_since parts ⦃ b => b = parts.val.any newPart ⦄ := by
  unfold split_since split_since_loop
  apply loop.spec_decr_nat
    (measure := fun (_, i) => parts.length - i.val)
    (inv := fun (found, i) => i.val ≤ parts.length ∧ found = (parts.val.take i.val).any newPart)
  · rintro ⟨found, i⟩ ⟨hi, hf⟩
    unfold split_since_loop.body
    by_cases h : i < parts.len
    · simp only [h, ite_true]
      step as ⟨p, hp⟩
      have hb : ∀ {β} (k : Bool → Result β), (do
          let b ← same p.base Row.Missing
          let found1 ← if b = true then do
              let b1 ← same p.local Row.Missing
              if b1 = true then do
                let b2 ← same p.hub Row.Missing
                if b2 = true then ok found else ok true
              else ok true
            else ok found
          k found1) = k (found || newPart p) := by
        intro β k
        obtain ⟨b, l, h, _, _⟩ := p
        cases b <;> cases l <;> cases h <;> cases found <;> simp [same, newPart]
      rw [hb]
      step as ⟨i2, hi2⟩
      have hlt : i.val < parts.val.length := by scalar_tac
      refine ⟨by scalar_tac, ?_, by scalar_tac⟩
      rw [hi2, List.take_add_one, List.any_append, hf, hp]
      simp [hlt]
    · simp only [h, ite_false]
      have : parts.val.length ≤ i.val := by scalar_tac
      simp [hf, List.take_of_length_le this]
  · simp

theorem merge_parts_spec (parts : Slice Versions) :
    merge_parts parts ⦃ r => r.map (·.val) = parts.val.mapM (mergeRow · false) ⦄ := by
  unfold merge_parts merge_parts_loop
  apply WP.spec_bind (Pₘ := fun (m, asks) =>
    if asks then parts.val.mapM (mergeRow · false) = none
    else parts.val.mapM (mergeRow · false) = some m.val)
  · apply loop.spec_decr_nat
      (measure := fun (_, _, i) => parts.length - i.val)
      (inv := fun (m, asks, i) => i.val ≤ parts.length ∧ m.val.length ≤ i.val ∧
        if asks then (parts.val.take i.val).mapM (mergeRow · false) = none
        else (parts.val.take i.val).mapM (mergeRow · false) = some m.val)
    · rintro ⟨m, asks, i⟩ ⟨hi, hl, hm⟩
      unfold merge_parts_loop.body
      by_cases h : i < parts.len
      · simp only [h, ite_true]
        step as ⟨p, hp⟩
        step as ⟨o, ho⟩
        have hlt : i.val < parts.val.length := by scalar_tac
        have ht : (parts.val.take (i.val + 1)).mapM (mergeRow · false) =
            (do let a ← (parts.val.take i.val).mapM (mergeRow · false)
                let b ← o
                pure (a ++ [b])) := by
          rw [List.take_add_one, List.mapM_append, ho, hp]
          simp only [hlt, List.getElem?_eq_getElem, Option.toList_some, List.mapM_cons, List.mapM_nil]
          cases (parts.val.take i.val).mapM (mergeRow · false) <;>
            cases mergeRow (parts.val[i.val]) false <;> rfl
        cases o with
        | none =>
          simp only [bind_ok]
          step as ⟨i2, hi2⟩
          refine ⟨by scalar_tac, by scalar_tac, ?_, by scalar_tac⟩
          rw [hi2, ht]
          cases (parts.val.take i.val).mapM (mergeRow · false) <;> simp
        | some row =>
          step as ⟨m2, hm2⟩
          step as ⟨i2, hi2⟩
          refine ⟨by scalar_tac, by simp [hm2]; scalar_tac, ?_, by scalar_tac⟩
          rw [hi2, ht]
          cases asks
          · simp only [Bool.false_eq_true, ite_false] at hm ⊢
            rw [hm, hm2]; rfl
          · simp only [ite_true] at hm ⊢
            rw [hm]; rfl
      · simp only [h, ite_false]
        have : parts.val.length ≤ i.val := by scalar_tac
        simpa [List.take_of_length_le this] using hm
    · simp
  · rintro ⟨m, asks⟩ hm
    cases asks
    · simp only [Bool.false_eq_true, ite_false] at hm ⊢
      simp [hm]
    · simpa using hm.symm

theorem take_spec (f : Family) (side : Side) :
    take f side ⦃ m => m.whole = f.whole.on side ∧ m.parts.val = f.parts.val.map (·.on side) ⦄ := by
  have hon : ∀ v, on side v = ok (v.on side) := by
    intro v; cases side <;> simp [on, Versions.on]
  unfold take take_loop
  apply WP.spec_bind (Pₘ := fun (v, m) => v = f.whole ∧ m.val = f.parts.val.map (·.on side))
  · apply loop.spec_decr_nat
      (measure := fun (_, i) => f.parts.length - i.val)
      (inv := fun (m, i) => i.val ≤ f.parts.length ∧ m.val = (f.parts.val.take i.val).map (·.on side))
    · rintro ⟨m, i⟩ ⟨hi, hm⟩
      unfold take_loop.body
      by_cases h : i < f.parts.len
      · simp only [h, ite_true]
        step as ⟨v, hv⟩
        rw [hon]
        simp only [bind_ok]
        have hlt : i.val < f.parts.val.length := by scalar_tac
        have : m.val.length ≤ i.val := by simp [hm]
        step as ⟨m2, hm2⟩
        step as ⟨i2, hi2⟩
        refine ⟨by scalar_tac, ?_, by scalar_tac⟩
        rw [hi2, hm2, hm, List.take_add_one, List.map_append, hv]
        simp [hlt]
      · simp only [h, ite_false]
        have : f.parts.val.length ≤ i.val := by scalar_tac
        simp [hm, List.take_of_length_le this]
    · simp
  · rintro ⟨v, m⟩ ⟨hv, hm⟩
    simp [hon, hv, hm]

/-- What `merge` computes -/
def mergeFamily (f : Family) : Option (Row × List Row) :=
  match mergeRow f.whole (f.parts.val.any newPart), f.parts.val.mapM (mergeRow · false) with
  | some w, some ps => if w.isShown && ps.any Row.isShown then none else some (w, ps)
  | _, _ => none

def Merged.rows (m : Merged) : Row × List Row := (m.whole, m.parts.val)

theorem merge_spec (f : Family) : merge f ⦃ r => r.map Merged.rows = mergeFamily f ⦄ := by
  unfold merge
  apply WP.spec_bind (split_since_spec _)
  rintro b rfl
  apply WP.spec_bind (merge_row_spec _ _)
  rintro w hw
  apply WP.spec_bind (merge_parts_spec _)
  rintro ps hps
  replace hw : w = mergeRow f.whole (f.parts.val.any newPart) := by
    rw [hw]; simp [alloc.vec.Vec.deref]
  replace hps : ps.map (·.val) = f.parts.val.mapM (mergeRow · false) := by
    rw [hps]; simp [alloc.vec.Vec.deref]
  unfold mergeFamily
  rw [← hw, ← hps]
  cases w with
  | none => simp
  | some w =>
    cases ps with
    | none => simp
    | some ps =>
      apply WP.spec_bind (shown_spec _)
      rintro b rfl
      cases h : w.isShown
      · simp [h, Merged.rows]
      · simp only [ite_true]
        apply WP.spec_bind (any_shown_spec _)
        intro b hb
        replace hb : b = ps.val.any Row.isShown := by rw [hb]; simp [alloc.vec.Vec.deref]
        subst hb
        cases h2 : ps.val.any Row.isShown <;> simp [h, h2, Merged.rows]

/-! ### What people care about -/

/-- Two versions of a transaction, seen from the other device -/
def Family.mirrors (f g : Family) : Prop :=
  g.whole = f.whole.swap ∧ g.parts.val = f.parts.val.map Versions.swap

/-- **It never counts twice.** Whatever both sides did: if nobody is asked, then the
transaction isn't there whole and in parts. -/
theorem never_twice (f : Family) :
    merge f ⦃ r => ∀ m, r = some m → ¬ (m.whole.isShown ∧ ∃ p ∈ m.parts.val, p.isShown) ⦄ := by
  apply WP.spec_mono (merge_spec f)
  rintro r hr m rfl ⟨hw, p, hp, hs⟩
  simp only [Option.map_some, Merged.rows] at hr
  unfold mergeFamily at hr
  split at hr
  · split at hr
    · simp at hr
    · rename_i h
      simp only [Option.some.injEq, Prod.mk.injEq] at hr
      obtain ⟨rfl, rfl⟩ := hr
      exact h (by simp only [hw, Bool.true_and, List.any_eq_true]; exact ⟨p, hp, hs⟩)
  · simp at hr

/-- **Whoever wins, wins all of it.** The transaction and every part are as they were on
that side, so it counts once if it did there. -/
theorem winner_takes_all (f : Family) (side : Side)
    (once : ¬ ((f.whole.on side).isShown ∧ ∃ p ∈ f.parts.val, (p.on side).isShown)) :
    take f side ⦃ m => m.whole = f.whole.on side ∧ m.parts.val = f.parts.val.map (·.on side) ∧
      ¬ (m.whole.isShown ∧ ∃ p ∈ m.parts.val, p.isShown) ⦄ := by
  apply WP.spec_mono (take_spec f side)
  rintro m ⟨hw, hp⟩
  refine ⟨hw, hp, ?_⟩
  simpa [hw, hp] using once

theorem mergeRow_keeps (v : Versions) (split : Bool) (side : Side)
    (here : v.on side = .Shown) (there : v.on side.other = v.base) :
    mergeRow v split = some .Shown := by
  obtain ⟨b, l, h, le, he⟩ := v
  cases side <;> simp only [Versions.on, Side.other] at here there <;> subst here there
  · simp [mergeRow, Row.isShown]
  · by_cases h : l = .Shown
    · simp [mergeRow, h]
    · simp [mergeRow, h, Ne.symm h, Row.isShown]

theorem mapM_get {α β} (f : α → Option β) (l : List α) (r : List β) (h : l.mapM f = some r) :
    ∃ hl : r.length = l.length, ∀ i (hi : i < l.length), f l[i] = some (r[i]'(hl ▸ hi)) := by
  induction l generalizing r with
  | nil => simp_all
  | cons a l ih =>
    simp only [List.mapM_cons, Option.bind_eq_bind, Option.bind_eq_some_iff, Option.pure_def,
      Option.some.injEq] at h
    obtain ⟨b, hb, rs, hrs, rfl⟩ := h
    obtain ⟨hl, hi⟩ := ih rs hrs
    refine ⟨by simp [hl], ?_⟩
    intro i hlt
    cases i with
    | zero => simpa using hb
    | succ i => simpa using hi i (by simpa using hlt)

/-- What an answer without a question consists of -/
theorem merge_some (f : Family) :
    merge f ⦃ r => ∀ m, r = some m → mergeRow f.whole (f.parts.val.any newPart) = some m.whole ∧
      f.parts.val.mapM (mergeRow · false) = some m.parts.val ⦄ := by
  apply WP.spec_mono (merge_spec f)
  rintro r hr m rfl
  simp only [Option.map_some, Merged.rows] at hr
  unfold mergeFamily at hr
  split at hr
  · split at hr
    · simp at hr
    · simp_all
  · simp at hr

/-- **Nothing gets lost.** What people see on one side and the other side did nothing
about is still there, unless somebody is asked. -/
theorem nothing_lost (f : Family) (side : Side) :
    merge f ⦃ r => ∀ m, r = some m →
      (f.whole.on side = .Shown → f.whole.on side.other = f.whole.base → m.whole = .Shown) ∧
      ∃ hl : m.parts.val.length = f.parts.val.length, ∀ i (hi : i < f.parts.val.length),
        f.parts.val[i].on side = .Shown → f.parts.val[i].on side.other = f.parts.val[i].base →
        m.parts.val[i]'(hl ▸ hi) = .Shown ⦄ := by
  apply WP.spec_mono (merge_some f)
  intro r hr m hm
  obtain ⟨hw, hp⟩ := hr m hm
  refine ⟨fun h1 h2 => ?_, ?_⟩
  · have := mergeRow_keeps f.whole (f.parts.val.any newPart) side h1 h2
    simp_all
  · obtain ⟨hl, hi⟩ := mapM_get _ _ _ hp
    refine ⟨hl, fun i hlt h1 h2 => ?_⟩
    have := mergeRow_keeps f.parts.val[i] false side h1 h2
    have := hi i hlt
    simp_all

theorem mergeRow_swap (v : Versions) (split : Bool) : mergeRow v.swap split = mergeRow v split := by
  obtain ⟨b, l, h, le, he⟩ := v
  simp only [mergeRow, Versions.swap]
  by_cases h1 : l = h
  · simp [h1]
  · by_cases h2 : h = b
    · have h3 : l ≠ b := fun e => h1 (e.trans h2.symm)
      simp [h2, h3, Ne.symm h3]
    · by_cases h3 : l = b
      · simp [h2, h3, Ne.symm h2]
      · simp only [h1, Ne.symm h1, h2, h3, ite_false]
        cases l <;> cases h <;> simp
        rename_i a b
        have hne : a.val ≠ b.val := fun e => h1 (by rw [UScalar.eq_of_val_eq e])
        have : (if a.val < b.val then b else a) = (if b.val < a.val then a else b) := by
          rcases Nat.lt_or_gt_of_ne hne with h | h
          · simp [h, Nat.lt_asymm h]
          · simp [h, Nat.lt_asymm h]
        rw [this]

/-- **It doesn't matter who syncs first.** Both devices come to the same. -/
theorem same_for_both (f g : Family) (h : f.mirrors g) :
    merge f ⦃ r => merge g ⦃ r' => r.map Merged.rows = r'.map Merged.rows ⦄ ⦄ := by
  apply WP.spec_mono (merge_spec f)
  intro r hr
  apply WP.spec_mono (merge_spec g)
  intro r' hr'
  rw [hr, hr']
  obtain ⟨hw, hp⟩ := h
  have hn : ∀ p : Versions, newPart p.swap = newPart p := by
    intro p
    obtain ⟨b, l, h, _, _⟩ := p
    cases b <;> cases l <;> cases h <;> simp [newPart, Versions.swap]
  unfold mergeFamily
  rw [hw, hp, mergeRow_swap, List.any_map, List.mapM_map]
  simp only [Function.comp_def, hn, mergeRow_swap]

#print axioms never_twice
#print axioms winner_takes_all
#print axioms nothing_lost
#print axioms same_for_both

end together
