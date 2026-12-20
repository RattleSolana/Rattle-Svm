; Rattle source model. Every expression carries both a value and a
; success condition. A value matters only if the computation succeeds.
(set-option :produce-models true)
(declare-datatypes () ((EvalInt (intResult (valInt Int) (okInt Bool)))
                       (EvalBool (boolResult (valBool Bool) (okBool Bool)))))
(define-fun fits ((x Int)) Bool (and (<= 0 x) (<= x 18446744073709551615)))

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

(define-fun checked ((x EvalInt) (y EvalInt) (r Int)) EvalInt
  (intResult r (and (okInt x) (okInt y) (fits r))))
(define-fun add64 ((x EvalInt) (y EvalInt)) EvalInt
  (checked x y (+ (valInt x) (valInt y))))
(define-fun sub64 ((x EvalInt) (y EvalInt)) EvalInt
  (checked x y (- (valInt x) (valInt y))))
(define-fun mul64 ((x EvalInt) (y EvalInt)) EvalInt
  (checked x y (* (valInt x) (valInt y))))
; On the valid path both operands are nonnegative and the divisor is positive.
(define-fun div64 ((x EvalInt) (y EvalInt)) EvalInt
  (afterInt (distinct (valInt y) 0) (checked x y (div (valInt x) (valInt y)))))
(define-fun rem64 ((x EvalInt) (y EvalInt)) EvalInt
  (afterInt (distinct (valInt y) 0) (checked x y (mod (valInt x) (valInt y)))))
