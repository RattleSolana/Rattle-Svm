; Rattle source model. Every expression carries both a value and a
; success condition. A value matters only if the computation succeeds.
(set-option :produce-models true)
(declare-datatypes () ((EvalInt (intResult (valInt Int) (okInt Bool)))
                       (EvalBool (boolResult (valBool Bool) (okBool Bool)))))
(define-fun fits ((x Int) (maximum Int)) Bool (and (<= 0 x) (<= x maximum)))

; Even a discarded binding or argument must have evaluated successfully.
(define-fun afterInt ((valid Bool) (x EvalInt)) EvalInt
  (intResult (valInt x) (and valid (okInt x))))
(define-fun afterBool ((valid Bool) (x EvalBool)) EvalBool
  (boolResult (valBool x) (and valid (okBool x))))

; Only the taken branch needs to succeed. This also gives short circuiting.
(define-fun chooseInt ((c EvalBool) (a EvalInt) (b EvalInt)) EvalInt
  (afterInt (okBool c) (ite (valBool c) a b)))
(define-fun chooseBool ((c EvalBool) (a EvalBool) (b EvalBool)) EvalBool
  (afterBool (okBool c) (ite (valBool c) a b)))
(define-fun negate ((x EvalBool)) EvalBool
  (boolResult (not (valBool x)) (okBool x)))

; Each operation uses the width of its operands, even when the result is
; immediately cast or discarded.
(define-fun checked ((x EvalInt) (y EvalInt) (r Int) (maximum Int)) EvalInt
  (intResult r (and (okInt x) (okInt y) (fits r maximum))))
(define-fun addInt ((x EvalInt) (y EvalInt) (maximum Int)) EvalInt
  (checked x y (+ (valInt x) (valInt y)) maximum))
(define-fun subInt ((x EvalInt) (y EvalInt) (maximum Int)) EvalInt
  (checked x y (- (valInt x) (valInt y)) maximum))
(define-fun mulInt ((x EvalInt) (y EvalInt) (maximum Int)) EvalInt
  (checked x y (* (valInt x) (valInt y)) maximum))
; On the valid path both operands are nonnegative and the divisor is positive.
(define-fun divInt ((x EvalInt) (y EvalInt) (maximum Int)) EvalInt
  (afterInt (distinct (valInt y) 0) (checked x y (div (valInt x) (valInt y)) maximum)))
(define-fun remInt ((x EvalInt) (y EvalInt) (maximum Int)) EvalInt
  (afterInt (distinct (valInt y) 0) (checked x y (mod (valInt x) (valInt y)) maximum)))

; Rattle's unsigned narrowing cast keeps the low word. Any range check
; must come from executable code or a separately stated precondition.
(define-fun low64 ((x EvalInt)) EvalInt
  (intResult (ite (fits (valInt x) 18446744073709551615)
                  (valInt x) (mod (valInt x) 18446744073709551616))
             (okInt x)))
