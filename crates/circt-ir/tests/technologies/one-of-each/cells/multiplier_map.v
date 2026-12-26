module \$multiplier #(parameter HOLDS = 0) (
	input CLK, EN,
	input [15:0] A, B,
	output [31:0] Y
);
	MUL16 #(.HOLDS(HOLDS)) _TECHMAP_REPLACE_ (.C(CLK), .E(EN), .A(A), .B(B), .P(Y));
endmodule
