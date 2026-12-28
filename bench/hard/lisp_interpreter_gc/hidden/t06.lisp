; quoted data, dotted pairs and nested structure from the reader
(define data '((a . (1 2 3)) (b . (4 (5 6) 7)) (c . "see") (d e . (f g . (h (i (j (k))))))
               (l . (m . (n . (o . (p q r s t u v w x y z))))) 'quoted ''twice))
(define (churn n) (while (> n 0) (list n n n) (set! n (- n 1))))
(churn 100)
(write data)
(define (f) '(1 . (2 . (3 (4 . (5 6)) . (7 8)))))
(churn 100)
(write (f))
