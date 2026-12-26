module \$adder (input A, B, CARRY_IN, output Y, CARRY_OUT);
	CARRY _TECHMAP_REPLACE_ (.A(A), .B(B), .CI(CARRY_IN), .S(Y), .CO(CARRY_OUT));
endmodule
