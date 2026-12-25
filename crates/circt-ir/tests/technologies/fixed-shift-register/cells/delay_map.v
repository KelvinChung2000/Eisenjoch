module \$delay #(parameter DEPTH = 4) (input CLK, D, output Q);
	DELAY #(.DEPTH(DEPTH)) _TECHMAP_REPLACE_ (.C(CLK), .D(D), .Q(Q));
endmodule
